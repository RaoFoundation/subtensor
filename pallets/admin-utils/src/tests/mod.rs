use crate::{Error, pallet::PrecompileEnable};
use codec::{Decode, Encode};
use frame_support::{
    assert_err, assert_noop, assert_ok,
    dispatch::{DispatchClass, GetDispatchInfo, Pays},
    sp_runtime::DispatchError,
    traits::{Currency as _, Hooks},
};
use frame_system::Config;
use pallet_subtensor::{
    Error as SubtensorError, Event, MaxRegistrationsPerBlock, SubnetOwner,
    TargetRegistrationsPerInterval, Tempo, WeightsVersionKeyRateLimit,
    subnets::mechanism::MAX_MECHANISM_COUNT_PER_SUBNET,
    utils::rate_limiting::{Hyperparameter, TransactionType},
    *,
};
use sp_consensus_grandpa::AuthorityId as GrandpaId;
use sp_core::{Get, Pair, U256, ed25519};
use sp_runtime::PerU16;
use substrate_fixed::types::I96F32;
use subtensor_runtime_common::{MechId, NetUid, TaoBalance, Token};
mod commit_burn;
pub mod mock;
mod pow_difficulty;
mod swap_basket_liquidity_cap;
use mock::*;

#[test]
fn test_sudo_set_transaction_and_key_costs() {
    new_test_ext().execute_with(|| {
        use subtensor_transaction_fee::transaction_fee_parameters::*;
        assert_eq!(
            WeightFeePerRefTime::<Test>::get(),
            sp_runtime::Perbill::from_parts(250_000)
        );
        assert_eq!(
            LengthFeePerByte::<Test>::get(),
            sp_runtime::Perbill::from_parts(500_000_000)
        );
        assert_eq!(
            MinimumFeeMultiplier::<Test>::get(),
            sp_runtime::FixedU128::from_u32(1)
        );
        assert_eq!(ColdkeySwapCost::<Test>::get(), TaoBalance::new(100_000_000));
        assert_eq!(HotkeySwapCost::<Test>::get(), TaoBalance::new(1_000_000));
        assert_noop!(
            AdminUtils::sudo_set_weight_fee(RuntimeOrigin::signed(U256::from(1)), 0),
            DispatchError::BadOrigin
        );
        assert_noop!(
            AdminUtils::sudo_set_minimum_fee_multiplier(
                RuntimeOrigin::root(),
                sp_runtime::FixedU128::from_rational(3, 2)
            ),
            Error::<Test>::InvalidValue
        );
        assert_eq!(
            MinimumFeeMultiplier::<Test>::get(),
            sp_runtime::FixedU128::from_u32(1)
        );
        assert_ok!(AdminUtils::sudo_set_weight_fee(RuntimeOrigin::root(), 0));
        assert_ok!(AdminUtils::sudo_set_length_fee(RuntimeOrigin::root(), 0));
        assert_ok!(AdminUtils::sudo_set_minimum_fee_multiplier(
            RuntimeOrigin::root(),
            sp_runtime::FixedU128::from_u32(0)
        ));
        assert_ok!(AdminUtils::sudo_set_default_swap_fee_rate(
            RuntimeOrigin::root(),
            0
        ));
        assert_ok!(AdminUtils::sudo_set_coldkey_swap_cost(
            RuntimeOrigin::root(),
            TaoBalance::ZERO
        ));
        assert_ok!(AdminUtils::sudo_set_hotkey_swap_cost(
            RuntimeOrigin::root(),
            TaoBalance::ZERO
        ));
        assert!(WeightFeePerRefTime::<Test>::get().is_zero());
        assert!(LengthFeePerByte::<Test>::get().is_zero());
        assert_eq!(
            MinimumFeeMultiplier::<Test>::get(),
            sp_runtime::FixedU128::from_u32(0)
        );
        assert_eq!(
            pallet_transaction_payment::NextFeeMultiplier::<Test>::get(),
            sp_runtime::FixedU128::from_u32(0)
        );
        assert_eq!(pallet_subtensor_swap::DefaultFeeRateStore::<Test>::get(), 0);
        assert_eq!(ColdkeySwapCost::<Test>::get(), TaoBalance::ZERO);
        assert_eq!(HotkeySwapCost::<Test>::get(), TaoBalance::ZERO);
    });
}

#[test]
fn test_sudo_set_hashed_account_registration_deposit() {
    new_test_ext().execute_with(|| {
        let default = TaoBalance::new(200_000_000);
        let updated = TaoBalance::new(350_000_000);
        assert!(!sp_io::storage::exists(&MockRegistrationDeposit::key()));
        assert_eq!(MockRegistrationDeposit::get(), default);
        for origin in [RuntimeOrigin::signed(U256::from(1)), RuntimeOrigin::none()] {
            assert_noop!(
                AdminUtils::sudo_set_hashed_account_registration_deposit(origin, updated),
                DispatchError::BadOrigin
            );
        }
        assert!(!sp_io::storage::exists(&MockRegistrationDeposit::key()));
        for value in [updated, TaoBalance::new(0), default] {
            assert_ok!(AdminUtils::sudo_set_hashed_account_registration_deposit(
                RuntimeOrigin::root(),
                value
            ));
            assert_eq!(MockRegistrationDeposit::get(), value);
            frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::AdminUtils(
                crate::Event::HashedAccountRegistrationDepositSet { value },
            ));
        }
    });
}

#[test]
fn test_sudo_set_default_take() {
    new_test_ext().execute_with(|| {
        let to_be_set = PerU16::from_parts(10);
        let init_value: u16 = SubtensorModule::get_default_delegate_take();
        assert_eq!(
            AdminUtils::sudo_set_default_take(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(0)),
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(SubtensorModule::get_default_delegate_take(), init_value);
        assert_ok!(AdminUtils::sudo_set_default_take(
            <<Test as Config>::RuntimeOrigin>::root(),
            to_be_set
        ));
        assert_eq!(
            SubtensorModule::get_default_delegate_take(),
            to_be_set.deconstruct()
        );
    });
}

#[test]
fn test_sudo_set_serving_rate_limit() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(3);
        let to_be_set: u64 = 10;
        let init_value: u64 = SubtensorModule::get_serving_rate_limit(netuid);
        assert_eq!(
            AdminUtils::sudo_set_serving_rate_limit(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(SubtensorModule::get_serving_rate_limit(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_serving_rate_limit(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_serving_rate_limit(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_set_min_difficulty() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u64 = 10;
        add_network(netuid, 10);
        let init_value: u64 = SubtensorModule::get_min_difficulty(netuid);
        assert_eq!(
            AdminUtils::sudo_set_min_difficulty(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_min_difficulty(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_min_difficulty(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_min_difficulty(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_min_difficulty(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_set_max_difficulty() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u64 = 10;
        add_network(netuid, 10);
        let init_value: u64 = SubtensorModule::get_max_difficulty(netuid);
        assert_eq!(
            AdminUtils::sudo_set_max_difficulty(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_max_difficulty(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_max_difficulty(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_max_difficulty(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_max_difficulty(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_set_weights_version_key() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u64 = 10;
        add_network(netuid, 10);
        let init_value: u64 = SubtensorModule::get_weights_version_key(netuid);
        assert_eq!(
            AdminUtils::sudo_set_weights_version_key(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_weights_version_key(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_weights_version_key(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_weights_version_key(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_weights_version_key(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_set_weights_version_key_rate_limit() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u64 = 10;

        let sn_owner = U256::from(1);
        add_network(netuid, 10);
        // Set the Subnet Owner
        SubnetOwner::<Test>::insert(netuid, sn_owner);

        let rate_limit = WeightsVersionKeyRateLimit::<Test>::get();
        let tempo = Tempo::<Test>::get(netuid);

        let rate_limit_period = rate_limit * (tempo as u64);

        assert_ok!(AdminUtils::sudo_set_weights_version_key(
            <<Test as Config>::RuntimeOrigin>::signed(sn_owner),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_weights_version_key(netuid), to_be_set);

        // Try to set again with
        // Assert rate limit not passed
        assert!(
            !TransactionType::SetWeightsVersionKey
                .passes_rate_limit_on_subnet::<Test>(&sn_owner, netuid)
        );

        // Try transaction
        assert_noop!(
            AdminUtils::sudo_set_weights_version_key(
                <<Test as Config>::RuntimeOrigin>::signed(sn_owner),
                netuid,
                to_be_set + 1
            ),
            pallet_subtensor::Error::<Test>::TxRateLimitExceeded
        );

        // Wait for rate limit to pass
        run_to_block(rate_limit_period + 1);
        assert!(
            TransactionType::SetWeightsVersionKey
                .passes_rate_limit_on_subnet::<Test>(&sn_owner, netuid)
        );

        // Try transaction
        assert_ok!(AdminUtils::sudo_set_weights_version_key(
            <<Test as Config>::RuntimeOrigin>::signed(sn_owner),
            netuid,
            to_be_set + 1
        ));
        assert_eq!(
            SubtensorModule::get_weights_version_key(netuid),
            to_be_set + 1
        );
    });
}

#[test]
fn test_sudo_set_weights_version_key_rate_limit_root() {
    // root should not be effected by rate limit
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u64 = 10;

        let sn_owner = U256::from(1);
        add_network(netuid, 10);
        // Set the Subnet Owner
        SubnetOwner::<Test>::insert(netuid, sn_owner);

        let rate_limit = WeightsVersionKeyRateLimit::<Test>::get();
        let tempo: u16 = Tempo::<Test>::get(netuid);

        let rate_limit_period = rate_limit * (tempo as u64);
        // Verify the rate limit is more than 0 blocks
        assert!(rate_limit_period > 0);

        assert_ok!(AdminUtils::sudo_set_weights_version_key(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_weights_version_key(netuid), to_be_set);

        // Try transaction
        assert_ok!(AdminUtils::sudo_set_weights_version_key(
            <<Test as Config>::RuntimeOrigin>::signed(sn_owner),
            netuid,
            to_be_set + 1
        ));
        assert_eq!(
            SubtensorModule::get_weights_version_key(netuid),
            to_be_set + 1
        );
    });
}

#[test]
fn test_sudo_set_weights_set_rate_limit() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u64 = 10;
        add_network(netuid, 10);
        let init_value: u64 = SubtensorModule::get_weights_set_rate_limit(netuid);
        assert_eq!(
            AdminUtils::sudo_set_weights_set_rate_limit(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_weights_set_rate_limit(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(
            SubtensorModule::get_weights_set_rate_limit(netuid),
            init_value
        );
        assert_ok!(AdminUtils::sudo_set_weights_set_rate_limit(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(
            SubtensorModule::get_weights_set_rate_limit(netuid),
            to_be_set
        );
    });
}

#[test]
fn test_sudo_set_max_timelocked_commits_per_hotkey() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);
        assert_eq!(
            SubtensorModule::get_max_timelocked_commits_per_hotkey(netuid),
            10
        );

        assert_noop!(
            AdminUtils::sudo_set_max_timelocked_commits_per_hotkey(
                RuntimeOrigin::signed(U256::from(1)),
                netuid,
                1,
            ),
            DispatchError::BadOrigin
        );
        assert_noop!(
            AdminUtils::sudo_set_max_timelocked_commits_per_hotkey(
                RuntimeOrigin::root(),
                netuid.next(),
                1,
            ),
            Error::<Test>::SubnetDoesNotExist
        );
        assert_eq!(
            SubtensorModule::get_max_timelocked_commits_per_hotkey(netuid),
            10
        );

        for max_commits in [1, 0, 11, u8::MAX, 10] {
            assert_ok!(AdminUtils::sudo_set_max_timelocked_commits_per_hotkey(
                RuntimeOrigin::root(),
                netuid,
                max_commits,
            ));
            assert_eq!(
                SubtensorModule::get_max_timelocked_commits_per_hotkey(netuid),
                max_commits
            );
        }
    });
}

#[test]
fn test_sudo_set_adjustment_interval() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u16 = 10;
        add_network(netuid, 10);
        let init_value: u16 = SubtensorModule::get_adjustment_interval(netuid);
        assert_eq!(
            AdminUtils::sudo_set_adjustment_interval(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_adjustment_interval(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_adjustment_interval(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_adjustment_interval(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_adjustment_interval(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_set_adjustment_alpha() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u64 = 10;
        add_network(netuid, 10);
        let init_value: u64 = SubtensorModule::get_adjustment_alpha(netuid);
        assert_eq!(
            AdminUtils::sudo_set_adjustment_alpha(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_adjustment_alpha(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_adjustment_alpha(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_adjustment_alpha(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_adjustment_alpha(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_subnet_owner_cut_is_deprecated() {
    new_test_ext().execute_with(|| {
        let init_value: u16 = SubtensorModule::get_subnet_owner_cut();
        assert_noop!(
            AdminUtils::sudo_set_subnet_owner_cut(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(0)),
                10
            ),
            Error::<Test>::Deprecated
        );
        assert_noop!(
            AdminUtils::sudo_set_subnet_owner_cut(<<Test as Config>::RuntimeOrigin>::root(), 10),
            Error::<Test>::Deprecated
        );
        assert_eq!(SubtensorModule::get_subnet_owner_cut(), init_value);
    });
}

#[test]
fn test_sudo_set_immunity_period() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u16 = 10;
        add_network(netuid, 10);
        let init_value: u16 = SubtensorModule::get_immunity_period(netuid);
        assert_eq!(
            AdminUtils::sudo_set_immunity_period(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_immunity_period(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_immunity_period(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_immunity_period(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_immunity_period(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_set_min_allowed_weights() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u16 = 10;
        add_network(netuid, 10);
        let init_value: u16 = SubtensorModule::get_min_allowed_weights(netuid);
        assert_eq!(
            AdminUtils::sudo_set_min_allowed_weights(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_min_allowed_weights(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_min_allowed_weights(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_min_allowed_weights(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_min_allowed_weights(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_set_max_allowed_uids() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u16 = 12;
        add_network(netuid, 10);
        MaxRegistrationsPerBlock::<Test>::insert(netuid, 256);
        TargetRegistrationsPerInterval::<Test>::insert(netuid, 256);

        for i in 0..=8 {
            let hotkey = U256::from(i * 1000);
            let coldkey = U256::from(i * 1000 + i);

            let funds: u64 = 1_000_000_000_000_000; // 1,000,000 TAO (in RAO)
            let _ = Balances::deposit_creating(&coldkey, Balance::from(funds));
            let _ = Balances::deposit_creating(&hotkey, Balance::from(funds)); // defensive

            register_ok_neuron(netuid, hotkey, coldkey, 0);
            step_block(1);
        }

        // Bad origin that is not root or subnet owner
        assert_noop!(
            AdminUtils::sudo_set_max_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(42)),
                netuid,
                to_be_set
            ),
            DispatchError::BadOrigin
        );

        // Random netuid that doesn't exist
        assert_noop!(
            AdminUtils::sudo_set_max_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                NetUid::from(42),
                to_be_set
            ),
            Error::<Test>::SubnetDoesNotExist
        );

        // Trying to set max allowed uids less than min allowed uids
        assert_noop!(
            AdminUtils::sudo_set_max_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                SubtensorModule::get_min_allowed_uids(netuid) - 1
            ),
            Error::<Test>::MaxAllowedUidsLessThanMinAllowedUids
        );

        // Trying to set max allowed uids less than current uids
        assert_noop!(
            AdminUtils::sudo_set_max_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                SubtensorModule::get_subnetwork_n(netuid) - 1
            ),
            Error::<Test>::MaxAllowedUIdsLessThanCurrentUIds
        );

        // Trying to set max allowed uids greater than default max allowed uids
        assert_noop!(
            AdminUtils::sudo_set_max_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                DefaultMaxAllowedUids::<Test>::get() + 1
            ),
            Error::<Test>::MaxAllowedUidsGreaterThanDefaultMaxAllowedUids
        );

        // Trying to set max allowed uids that would cause max_allowed_uids * mechanism_count > 256
        MaxAllowedUids::<Test>::insert(netuid, 8);
        MechanismCountCurrent::<Test>::insert(netuid, MechId::from(32));
        let large_max_uids = 16;
        assert_noop!(
            AdminUtils::sudo_set_max_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                large_max_uids
            ),
            SubtensorError::<Test>::TooManyUIDsPerMechanism
        );
        MechanismCountCurrent::<Test>::insert(netuid, MechId::from(1));

        // Normal case
        assert_ok!(AdminUtils::sudo_set_max_allowed_uids(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_max_allowed_uids(netuid), to_be_set);

        // Exact current case
        assert_ok!(AdminUtils::sudo_set_max_allowed_uids(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            SubtensorModule::get_subnetwork_n(netuid)
        ));
        assert_eq!(
            SubtensorModule::get_max_allowed_uids(netuid),
            SubtensorModule::get_subnetwork_n(netuid)
        );

        // Lower bound case
        SubtensorModule::set_min_allowed_uids(netuid, SubtensorModule::get_subnetwork_n(netuid));
        assert_ok!(AdminUtils::sudo_set_max_allowed_uids(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            SubtensorModule::get_min_allowed_uids(netuid)
        ));
        assert_eq!(
            SubtensorModule::get_max_allowed_uids(netuid),
            SubtensorModule::get_min_allowed_uids(netuid)
        );

        // Upper bound case
        assert_ok!(AdminUtils::sudo_set_max_allowed_uids(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            DefaultMaxAllowedUids::<Test>::get(),
        ));
        assert_eq!(
            SubtensorModule::get_max_allowed_uids(netuid),
            DefaultMaxAllowedUids::<Test>::get()
        );
    });
}

#[test]
fn test_sudo_set_kappa() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u16 = 10;
        add_network(netuid, 10);
        let init_value: u16 = SubtensorModule::get_kappa(netuid);
        assert_eq!(
            AdminUtils::sudo_set_kappa(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_kappa(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_kappa(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_kappa(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_kappa(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_set_rho() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u16 = 10;
        add_network(netuid, 10);
        let init_value: u16 = SubtensorModule::get_rho(netuid);
        assert_eq!(
            AdminUtils::sudo_set_rho(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_rho(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_rho(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_rho(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_rho(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_set_activity_cutoff() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u16 = pallet_subtensor::MinActivityCutoff::<Test>::get();
        add_network(netuid, 10);
        let init_value: u16 = SubtensorModule::get_activity_cutoff(netuid);
        assert_eq!(
            AdminUtils::sudo_set_activity_cutoff(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_activity_cutoff(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_activity_cutoff(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_activity_cutoff(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_activity_cutoff(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_set_activity_cutoff_factor() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);
        let owner = U256::from(5);
        SubnetOwner::<Test>::insert(netuid, owner);
        SubtensorModule::set_admin_freeze_window(0);

        // A non-owner signed origin is rejected.
        assert_eq!(
            AdminUtils::sudo_set_activity_cutoff_factor(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                5_000
            ),
            Err(DispatchError::BadOrigin)
        );

        // Out-of-bounds factors are rejected for owner and root alike.
        assert_noop!(
            AdminUtils::sudo_set_activity_cutoff_factor(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                MAX_ACTIVITY_CUTOFF_FACTOR_MILLI + 1
            ),
            SubtensorError::<Test>::ActivityCutoffFactorMilliOutOfBounds
        );

        // The owner can set a factor within bounds.
        assert_ok!(AdminUtils::sudo_set_activity_cutoff_factor(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            5_000
        ));
        assert_eq!(ActivityCutoffFactorMilli::<Test>::get(netuid), 5_000);

        // A second owner change within the rate limit is rejected; root bypasses it.
        assert_noop!(
            AdminUtils::sudo_set_activity_cutoff_factor(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                6_000
            ),
            SubtensorError::<Test>::TxRateLimitExceeded
        );
        assert_ok!(AdminUtils::sudo_set_activity_cutoff_factor(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            6_000
        ));
        assert_eq!(ActivityCutoffFactorMilli::<Test>::get(netuid), 6_000);
    });
}

#[test]
fn test_sudo_set_tempo_owner_and_root() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);
        let owner = U256::from(5);
        SubnetOwner::<Test>::insert(netuid, owner);
        SubtensorModule::set_admin_freeze_window(0);

        // A non-owner signed origin is rejected.
        assert_eq!(
            AdminUtils::sudo_set_tempo(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                MIN_TEMPO
            ),
            Err(DispatchError::BadOrigin)
        );

        // A nonexistent subnet is rejected for root.
        assert_noop!(
            AdminUtils::sudo_set_tempo(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                MIN_TEMPO
            ),
            SubtensorError::<Test>::SubnetNotExists
        );

        // The owner is bounded to [MIN_TEMPO, MAX_TEMPO].
        assert_noop!(
            AdminUtils::sudo_set_tempo(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                MIN_TEMPO - 1
            ),
            SubtensorError::<Test>::TempoOutOfBounds
        );
        assert_noop!(
            AdminUtils::sudo_set_tempo(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                MAX_TEMPO + 1
            ),
            SubtensorError::<Test>::TempoOutOfBounds
        );

        // Within bounds the owner change lands and resets the cycle.
        assert_ok!(AdminUtils::sudo_set_tempo(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            MIN_TEMPO
        ));
        assert_eq!(Tempo::<Test>::get(netuid), MIN_TEMPO);
        let now = SubtensorModule::get_current_block_as_u64();
        assert_eq!(LastEpochBlock::<Test>::get(netuid), now);

        // A second owner change within the MIN_TEMPO cooldown is rate-limited.
        assert_noop!(
            AdminUtils::sudo_set_tempo(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                MIN_TEMPO + 1
            ),
            SubtensorError::<Test>::TxRateLimitExceeded
        );

        // Root bypasses the bounds and the rate limit.
        assert_ok!(AdminUtils::sudo_set_tempo(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            10
        ));
        assert_eq!(Tempo::<Test>::get(netuid), 10);
    });
}

#[test]
fn test_sudo_set_target_registrations_per_interval() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u16 = 10;
        add_network(netuid, 10);
        let init_value: u16 = SubtensorModule::get_target_registrations_per_interval(netuid);
        assert_eq!(
            AdminUtils::sudo_set_target_registrations_per_interval(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_target_registrations_per_interval(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(
            SubtensorModule::get_target_registrations_per_interval(netuid),
            init_value
        );
        assert_ok!(AdminUtils::sudo_set_target_registrations_per_interval(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(
            SubtensorModule::get_target_registrations_per_interval(netuid),
            to_be_set
        );
    });
}

#[test]
fn test_sudo_set_difficulty() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u64 = 10;
        add_network(netuid, 10);
        let init_value: u64 = SubtensorModule::get_difficulty_as_u64(netuid);
        assert_eq!(
            AdminUtils::sudo_set_difficulty(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_difficulty(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_difficulty_as_u64(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_difficulty(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_difficulty_as_u64(netuid), to_be_set);

        pallet_subtensor::SubnetOwner::<Test>::insert(netuid, U256::from(1));
        assert_ok!(AdminUtils::sudo_set_difficulty(
            RuntimeOrigin::signed(U256::from(1)),
            netuid,
            init_value
        ));
        assert_eq!(SubtensorModule::get_difficulty_as_u64(netuid), init_value);
    });
}

#[test]
fn test_sudo_set_max_allowed_validators() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u16 = 10;
        add_network(netuid, 10);
        let init_value: u16 = SubtensorModule::get_max_allowed_validators(netuid);
        assert_eq!(
            AdminUtils::sudo_set_max_allowed_validators(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_max_allowed_validators(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(
            SubtensorModule::get_max_allowed_validators(netuid),
            init_value
        );
        assert_ok!(AdminUtils::sudo_set_max_allowed_validators(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(
            SubtensorModule::get_max_allowed_validators(netuid),
            to_be_set
        );
    });
}

#[test]
fn test_sudo_set_stake_threshold() {
    new_test_ext().execute_with(|| {
        let to_be_set: u64 = 10;
        let init_value: u64 = SubtensorModule::get_stake_threshold();
        assert_eq!(
            AdminUtils::sudo_set_stake_threshold(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(SubtensorModule::get_stake_threshold(), init_value);
        assert_ok!(AdminUtils::sudo_set_stake_threshold(
            <<Test as Config>::RuntimeOrigin>::root(),
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_stake_threshold(), to_be_set);
    });
}

#[test]
fn test_sudo_set_bonds_moving_average() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u64 = 10;
        add_network(netuid, 10);
        let init_value: u64 = SubtensorModule::get_bonds_moving_average(netuid.into());
        assert_eq!(
            AdminUtils::sudo_set_bonds_moving_average(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_bonds_moving_average(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(
            SubtensorModule::get_bonds_moving_average(netuid.into()),
            init_value
        );
        assert_ok!(AdminUtils::sudo_set_bonds_moving_average(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(
            SubtensorModule::get_bonds_moving_average(netuid.into()),
            to_be_set
        );
    });
}

#[test]
fn test_sudo_set_bonds_penalty() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u16 = 10;
        add_network(netuid, 10);
        let init_value: u16 = SubtensorModule::get_bonds_penalty(netuid);
        assert_eq!(
            AdminUtils::sudo_set_bonds_penalty(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_bonds_penalty(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_bonds_penalty(netuid), init_value);
        assert_ok!(AdminUtils::sudo_set_bonds_penalty(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_bonds_penalty(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_set_rao_recycled() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set = TaoBalance::from(10);
        add_network(netuid, 10);
        let init_value = SubtensorModule::get_rao_recycled(netuid);

        // Need to run from genesis block
        run_to_block(1);

        assert_eq!(
            AdminUtils::sudo_set_rao_recycled(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(0)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_rao_recycled(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );
        assert_eq!(SubtensorModule::get_rao_recycled(netuid), init_value);

        // Verify no events emitted matching the expected event
        assert_eq!(
            System::events()
                .iter()
                .filter(|r| r.event
                    == RuntimeEvent::SubtensorModule(Event::RAORecycledForRegistrationSet(
                        netuid, to_be_set
                    )))
                .count(),
            0
        );

        assert_ok!(AdminUtils::sudo_set_rao_recycled(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_rao_recycled(netuid), to_be_set);

        // Verify event emitted with correct values
        assert_eq!(
            System::events()
                .last()
                .unwrap_or_else(|| panic!(
                    "Expected there to be events: {:?}",
                    System::events().to_vec()
                ))
                .event,
            RuntimeEvent::SubtensorModule(Event::RAORecycledForRegistrationSet(netuid, to_be_set))
        );
    });
}

#[test]
fn test_sudo_set_network_lock_reduction_interval() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u64 = 7200;
        add_network(netuid, 10);

        let init_value: u64 = SubtensorModule::get_lock_reduction_interval();
        assert_eq!(
            AdminUtils::sudo_set_lock_reduction_interval(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(SubtensorModule::get_lock_reduction_interval(), init_value);
        assert_ok!(AdminUtils::sudo_set_lock_reduction_interval(
            <<Test as Config>::RuntimeOrigin>::root(),
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_lock_reduction_interval(), to_be_set);
    });
}

#[test]
fn test_sudo_set_network_pow_registration_allowed() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);
        assert!(!SubtensorModule::get_network_pow_registration_allowed(
            netuid
        ));
        assert_err!(
            AdminUtils::sudo_set_network_pow_registration_allowed(
                RuntimeOrigin::signed(U256::from(1)),
                netuid,
                true
            ),
            DispatchError::BadOrigin
        );
        assert_ok!(AdminUtils::sudo_set_network_pow_registration_allowed(
            RuntimeOrigin::root(),
            netuid,
            true
        ));
        assert!(SubtensorModule::get_network_pow_registration_allowed(
            netuid
        ));
        assert_ok!(AdminUtils::sudo_set_network_pow_registration_allowed(
            RuntimeOrigin::root(),
            netuid,
            false
        ));
        assert!(!SubtensorModule::get_network_pow_registration_allowed(
            netuid
        ));
    });
}

mod sudo_set_nominator_min_required_stake {
    use super::*;

    #[test]
    fn can_only_be_called_by_admin() {
        new_test_ext().execute_with(|| {
            let to_be_set = SubtensorModule::get_nominator_min_required_stake() + 5;
            assert_eq!(
                AdminUtils::sudo_set_nominator_min_required_stake(
                    <<Test as Config>::RuntimeOrigin>::signed(U256::from(0)),
                    to_be_set
                ),
                Err(DispatchError::BadOrigin)
            );
        });
    }

    #[test]
    fn sets_a_lower_value() {
        new_test_ext().execute_with(|| {
            assert_ok!(AdminUtils::sudo_set_nominator_min_required_stake(
                <<Test as Config>::RuntimeOrigin>::root(),
                10
            ));
            let default_min_stake = pallet_subtensor::DefaultMinStake::<Test>::get();
            assert_eq!(
                SubtensorModule::get_nominator_min_required_stake(),
                10 * default_min_stake.to_u64() / 1_000_000
            );

            assert_ok!(AdminUtils::sudo_set_nominator_min_required_stake(
                <<Test as Config>::RuntimeOrigin>::root(),
                5
            ));
            assert_eq!(
                SubtensorModule::get_nominator_min_required_stake(),
                5 * default_min_stake.to_u64() / 1_000_000
            );
        });
    }

    #[test]
    fn sets_a_higher_value() {
        new_test_ext().execute_with(|| {
            let to_be_set = SubtensorModule::get_nominator_min_required_stake() + 5;
            let default_min_stake = pallet_subtensor::DefaultMinStake::<Test>::get();
            assert_ok!(AdminUtils::sudo_set_nominator_min_required_stake(
                <<Test as Config>::RuntimeOrigin>::root(),
                to_be_set
            ));
            assert_eq!(
                SubtensorModule::get_nominator_min_required_stake(),
                to_be_set * default_min_stake.to_u64() / 1_000_000
            );
        });
    }
}

#[test]
fn test_sudo_set_tx_delegate_take_rate_limit() {
    new_test_ext().execute_with(|| {
        let to_be_set: u64 = 10;
        let init_value: u64 = SubtensorModule::get_tx_delegate_take_rate_limit();
        assert_eq!(
            AdminUtils::sudo_set_tx_delegate_take_rate_limit(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            SubtensorModule::get_tx_delegate_take_rate_limit(),
            init_value
        );
        assert_ok!(AdminUtils::sudo_set_tx_delegate_take_rate_limit(
            <<Test as Config>::RuntimeOrigin>::root(),
            to_be_set
        ));
        assert_eq!(
            SubtensorModule::get_tx_delegate_take_rate_limit(),
            to_be_set
        );
    });
}

#[test]
fn test_sudo_set_min_delegate_take() {
    new_test_ext().execute_with(|| {
        let to_be_set = PerU16::from_parts(u16::MAX / 100);
        let init_value = SubtensorModule::get_min_delegate_take();
        assert_eq!(
            AdminUtils::sudo_set_min_delegate_take(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(SubtensorModule::get_min_delegate_take(), init_value);
        assert_ok!(AdminUtils::sudo_set_min_delegate_take(
            <<Test as Config>::RuntimeOrigin>::root(),
            to_be_set
        ));
        assert_eq!(
            SubtensorModule::get_min_delegate_take(),
            to_be_set.deconstruct()
        );
    });
}

#[test]
fn test_sudo_set_min_childkey_take_per_subnet() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let owner = U256::from(10);
        let non_owner = U256::from(11);
        let take = PerU16::from_parts(SubtensorModule::get_max_childkey_take() / 2);

        add_network(netuid, 10);
        SubnetOwner::<Test>::insert(netuid, owner);

        assert_eq!(
            AdminUtils::sudo_set_min_childkey_take_per_subnet(
                <<Test as Config>::RuntimeOrigin>::signed(non_owner),
                netuid,
                take
            ),
            Err(DispatchError::BadOrigin)
        );

        assert_ok!(AdminUtils::sudo_set_min_childkey_take_per_subnet(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            take
        ));
        assert_eq!(
            SubtensorModule::get_min_childkey_take_for_subnet(netuid),
            take.deconstruct()
        );
        assert_eq!(
            SubtensorModule::get_effective_min_childkey_take(netuid),
            take.deconstruct()
        );
    });
}

#[test]
fn test_sudo_set_min_childkey_take_per_subnet_rejects_below_global() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let global_min: u16 = 100;

        add_network(netuid, 10);
        SubtensorModule::set_min_childkey_take(PerU16::from_parts(global_min));

        assert_noop!(
            AdminUtils::sudo_set_min_childkey_take_per_subnet(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                PerU16::from_parts(global_min - 1)
            ),
            Error::<Test>::InvalidValue
        );
        assert_ok!(AdminUtils::sudo_set_min_childkey_take_per_subnet(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            PerU16::from_parts(global_min)
        ));
    });
}

#[test]
fn test_sudo_set_commit_reveal_weights_enabled() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);

        let to_be_set: bool = false;
        let init_value: bool = SubtensorModule::get_commit_reveal_weights_enabled(netuid);

        assert_ok!(AdminUtils::sudo_set_commit_reveal_weights_enabled(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));

        assert!(init_value != to_be_set);
        assert_eq!(
            SubtensorModule::get_commit_reveal_weights_enabled(netuid),
            to_be_set
        );
    });
}

#[test]
fn test_sudo_set_liquid_alpha_enabled() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let enabled: bool = true;
        NetworksAdded::<Test>::insert(netuid, true);
        assert_eq!(!enabled, SubtensorModule::get_liquid_alpha_enabled(netuid));

        assert_ok!(AdminUtils::sudo_set_liquid_alpha_enabled(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            enabled
        ));

        assert_eq!(enabled, SubtensorModule::get_liquid_alpha_enabled(netuid));
    });
}

#[test]
fn test_sudo_set_liquid_alpha_consensus_mode() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        NetworksAdded::<Test>::insert(netuid, true);
        assert_eq!(
            SubtensorModule::get_liquid_alpha_consensus_mode(netuid),
            ConsensusMode::Auto
        );

        assert_err!(
            AdminUtils::sudo_set_liquid_alpha_consensus_mode(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                ConsensusMode::Previous,
            ),
            DispatchError::BadOrigin
        );

        for mode in [
            ConsensusMode::Current,
            ConsensusMode::Previous,
            ConsensusMode::Auto,
        ] {
            assert_ok!(AdminUtils::sudo_set_liquid_alpha_consensus_mode(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                mode,
            ));
            assert_eq!(
                SubtensorModule::get_liquid_alpha_consensus_mode(netuid),
                mode
            );
            frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::SubtensorModule(
                Event::LiquidAlphaConsensusModeSet(netuid, mode),
            ));
        }
    });
}

#[test]
fn test_subnet_owner_can_set_liquid_alpha_consensus_mode() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let owner = U256::from(10);
        add_network(netuid, 10);
        SubnetOwner::<Test>::insert(netuid, owner);
        SubtensorModule::set_admin_freeze_window(0);

        assert_ok!(AdminUtils::sudo_set_liquid_alpha_consensus_mode(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            ConsensusMode::Previous,
        ));
        assert_eq!(
            SubtensorModule::get_liquid_alpha_consensus_mode(netuid),
            ConsensusMode::Previous
        );
    });
}

#[test]
fn regression_liquid_alpha_consensus_mode_call_index() {
    let call = crate::Call::<Test>::sudo_set_liquid_alpha_consensus_mode {
        netuid: NetUid::from(1),
        mode: ConsensusMode::Auto,
    };

    assert_eq!(call.encode().first(), Some(&104));
}

#[test]
fn test_epoch_consensus_owner_root_and_unauthorized() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let owner = U256::from(10);
        add_network(netuid, 10);
        SubnetOwner::<Test>::insert(netuid, owner);
        SubtensorModule::set_admin_freeze_window(0);
        assert_eq!(
            SubtensorModule::get_epoch_consensus(netuid),
            EpochConsensus::Yuma
        );
        assert_noop!(
            AdminUtils::sudo_set_epoch_consensus(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(11)),
                netuid,
                EpochConsensus::Null,
            ),
            DispatchError::BadOrigin,
        );
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            EpochConsensus::Null,
        ));
        assert_eq!(
            SubtensorModule::get_epoch_consensus(netuid),
            EpochConsensus::Null
        );
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::SubtensorModule(
            Event::EpochConsensusSet(netuid, EpochConsensus::Null),
        ));
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            EpochConsensus::Yuma,
        ));
        assert_eq!(
            SubtensorModule::get_epoch_consensus(netuid),
            EpochConsensus::Yuma
        );
    });
}

#[test]
fn regression_epoch_consensus_wire_indices() {
    let call = crate::Call::<Test>::sudo_set_epoch_consensus {
        netuid: NetUid::from(1),
        mode: EpochConsensus::Null,
    };
    assert_eq!(call.encode().first(), Some(&111));
    assert_eq!(EpochConsensus::Yuma.encode(), vec![0]);
    assert_eq!(EpochConsensus::Null.encode(), vec![1]);
}

#[test]
fn test_epoch_consensus_rejects_missing_subnet() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            AdminUtils::sudo_set_epoch_consensus(
                <<Test as Config>::RuntimeOrigin>::root(),
                NetUid::from(123),
                EpochConsensus::Null,
            ),
            SubtensorError::<Test>::SubnetNotExists,
        );
        assert_eq!(
            SubtensorModule::get_epoch_consensus(NetUid::from(123)),
            EpochConsensus::Yuma
        );
    });
}

#[test]
fn test_sudo_set_alpha_sigmoid_steepness() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: i16 = 5000;
        add_network(netuid, 10);
        let init_value = SubtensorModule::get_alpha_sigmoid_steepness(netuid);
        assert_eq!(
            AdminUtils::sudo_set_alpha_sigmoid_steepness(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_eq!(
            AdminUtils::sudo_set_alpha_sigmoid_steepness(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid.next(),
                to_be_set
            ),
            Err(Error::<Test>::SubnetDoesNotExist.into())
        );

        let owner = U256::from(10);
        pallet_subtensor::SubnetOwner::<Test>::insert(netuid, owner);
        assert_eq!(
            AdminUtils::sudo_set_alpha_sigmoid_steepness(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                -to_be_set
            ),
            Err(Error::<Test>::NegativeSigmoidSteepness.into())
        );
        assert_eq!(
            SubtensorModule::get_alpha_sigmoid_steepness(netuid),
            init_value
        );
        assert_ok!(AdminUtils::sudo_set_alpha_sigmoid_steepness(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(
            SubtensorModule::get_alpha_sigmoid_steepness(netuid),
            to_be_set
        );
        assert_ok!(AdminUtils::sudo_set_alpha_sigmoid_steepness(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            -to_be_set
        ));
        assert_eq!(
            SubtensorModule::get_alpha_sigmoid_steepness(netuid),
            -to_be_set
        );
    });
}

#[test]
fn test_set_alpha_values_dispatch_info_ok() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let alpha_low = MIN_ALPHA_LOW;
        let alpha_high: u16 = u16::MAX - 10;
        let call = RuntimeCall::AdminUtils(crate::Call::sudo_set_alpha_values {
            netuid,
            alpha_low,
            alpha_high,
        });

        let dispatch_info = call.get_dispatch_info();

        assert_eq!(dispatch_info.class, DispatchClass::Normal);
        assert_eq!(dispatch_info.pays_fee, Pays::Yes);
    });
}

#[test]
fn test_sudo_get_set_alpha() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let alpha_low = MIN_ALPHA_LOW;
        let alpha_high: u16 = u16::MAX - 10;

        let hotkey: U256 = U256::from(1);
        let coldkey: U256 = U256::from(1 + 456);
        let signer = <<Test as Config>::RuntimeOrigin>::signed(coldkey);

        // Enable Liquid Alpha and setup
        SubtensorModule::set_liquid_alpha_enabled(netuid, true);
        pallet_subtensor::migrations::migrate_create_root_network::migrate_create_root_network::<
            Test,
        >();
        add_balance_to_coldkey_account(&coldkey, 1_000_000_000_000_000_u64.into());
        assert_ok!(SubtensorModule::root_register(signer.clone(), hotkey,));

        // Should fail as signer does not own the subnet
        assert_err!(
            AdminUtils::sudo_set_alpha_values(signer.clone(), netuid, alpha_low, alpha_high),
            DispatchError::BadOrigin
        );

        assert_ok!(SubtensorModule::register_network(signer.clone(), hotkey));

        assert_ok!(AdminUtils::sudo_set_alpha_values(
            signer.clone(),
            netuid,
            alpha_low,
            alpha_high
        ));
        let (grabbed_alpha_low, grabbed_alpha_high): (u16, u16) =
            SubtensorModule::get_alpha_values(netuid);

        log::info!("alpha_low: {grabbed_alpha_low:?} alpha_high: {grabbed_alpha_high:?}");
        assert_eq!(grabbed_alpha_low, alpha_low);
        assert_eq!(grabbed_alpha_high, alpha_high);

        // Convert the u16 values to decimal values
        fn unnormalize_u16_to_float(normalized_value: u16) -> f32 {
            const MAX_U16: u16 = 65535;
            normalized_value as f32 / MAX_U16 as f32
        }

        let alpha_low_decimal = unnormalize_u16_to_float(alpha_low);
        let alpha_high_decimal = unnormalize_u16_to_float(alpha_high);

        let (alpha_low_32, alpha_high_32) = SubtensorModule::get_alpha_values_32(netuid);

        let tolerance: f32 = 1e-6; // 0.000001

        // Check if the values are equal to the sixth decimal
        assert!(
            (alpha_low_32.to_num::<f32>() - alpha_low_decimal).abs() < tolerance,
            "alpha_low mismatch: {} != {}",
            alpha_low_32.to_num::<f32>(),
            alpha_low_decimal
        );
        assert!(
            (alpha_high_32.to_num::<f32>() - alpha_high_decimal).abs() < tolerance,
            "alpha_high mismatch: {} != {}",
            alpha_high_32.to_num::<f32>(),
            alpha_high_decimal
        );

        // 1. Liquid alpha disabled
        SubtensorModule::set_liquid_alpha_enabled(netuid, false);
        assert_err!(
            AdminUtils::sudo_set_alpha_values(signer.clone(), netuid, alpha_low, alpha_high),
            SubtensorError::<Test>::LiquidAlphaDisabled
        );
        // Correct scenario after error
        SubtensorModule::set_liquid_alpha_enabled(netuid, true); // Re-enable for further tests
        assert_ok!(AdminUtils::sudo_set_alpha_values(
            signer.clone(),
            netuid,
            alpha_low,
            alpha_high
        ));

        // 2. Alpha high too low
        let alpha_high_too_low = MIN_ALPHA_LOW - 1;
        assert_err!(
            AdminUtils::sudo_set_alpha_values(
                signer.clone(),
                netuid,
                alpha_low,
                alpha_high_too_low
            ),
            SubtensorError::<Test>::AlphaHighTooLow
        );
        // Correct scenario after error
        assert_ok!(AdminUtils::sudo_set_alpha_values(
            signer.clone(),
            netuid,
            alpha_low,
            alpha_high
        ));

        // 3. Alpha low too low or too high
        let alpha_low_too_low = MIN_ALPHA_LOW - 1;
        assert_err!(
            AdminUtils::sudo_set_alpha_values(
                signer.clone(),
                netuid,
                alpha_low_too_low,
                alpha_high
            ),
            SubtensorError::<Test>::AlphaLowOutOfRange
        );
        // Correct scenario after error
        assert_ok!(AdminUtils::sudo_set_alpha_values(
            signer.clone(),
            netuid,
            alpha_low,
            alpha_high
        ));

        let alpha_low_too_high = alpha_high + 1;
        assert_err!(
            AdminUtils::sudo_set_alpha_values(
                signer.clone(),
                netuid,
                alpha_low_too_high,
                alpha_high
            ),
            SubtensorError::<Test>::AlphaLowOutOfRange
        );
        // Correct scenario after error
        assert_ok!(AdminUtils::sudo_set_alpha_values(
            signer.clone(),
            netuid,
            alpha_low,
            alpha_high
        ));
    });
}

#[test]
fn test_sudo_set_coldkey_swap_announcement_delay() {
    new_test_ext().execute_with(|| {
        // Arrange
        let root = RuntimeOrigin::root();
        let non_root = RuntimeOrigin::signed(U256::from(1));
        let new_delay = 100u32.into();

        // Act & Assert: Non-root account should fail
        assert_noop!(
            AdminUtils::sudo_set_coldkey_swap_announcement_delay(non_root, new_delay),
            DispatchError::BadOrigin
        );

        // Act: Root account should succeed
        assert_ok!(AdminUtils::sudo_set_coldkey_swap_announcement_delay(
            root.clone(),
            new_delay
        ));

        // Assert: Check if the delay was actually set
        assert_eq!(
            pallet_subtensor::ColdkeySwapAnnouncementDelay::<Test>::get(),
            new_delay
        );

        // Act & Assert: Setting the same value again should succeed (idempotent operation)
        assert_ok!(AdminUtils::sudo_set_coldkey_swap_announcement_delay(
            root, new_delay
        ));

        // You might want to check for events here if your pallet emits them
        System::assert_last_event(Event::ColdkeySwapAnnouncementDelaySet(new_delay).into());
    });
}

#[test]
fn test_sudo_set_coldkey_swap_reannouncement_delay() {
    new_test_ext().execute_with(|| {
        // Arrange
        let root = RuntimeOrigin::root();
        let non_root = RuntimeOrigin::signed(U256::from(1));
        let new_delay = 100u32.into();

        // Act & Assert: Non-root account should fail
        assert_noop!(
            AdminUtils::sudo_set_coldkey_swap_reannouncement_delay(non_root, new_delay),
            DispatchError::BadOrigin
        );

        // Act: Root account should succeed
        assert_ok!(AdminUtils::sudo_set_coldkey_swap_reannouncement_delay(
            root.clone(),
            new_delay
        ));

        // Assert: Check if the delay was actually set
        assert_eq!(
            pallet_subtensor::ColdkeySwapReannouncementDelay::<Test>::get(),
            new_delay
        );

        // Act & Assert: Setting the same value again should succeed (idempotent operation)
        assert_ok!(AdminUtils::sudo_set_coldkey_swap_reannouncement_delay(
            root, new_delay
        ));

        // You might want to check for events here if your pallet emits them
        System::assert_last_event(Event::ColdkeySwapReannouncementDelaySet(new_delay).into());
    });
}

#[test]
fn test_sudo_set_max_epochs_per_block() {
    new_test_ext().execute_with(|| {
        let root = RuntimeOrigin::root();
        let non_root = RuntimeOrigin::signed(U256::from(1));
        let init_value = SubtensorModule::get_max_epochs_per_block();
        let to_be_set: u8 = init_value.saturating_add(3);

        // Non-root is rejected and leaves the value untouched.
        assert_noop!(
            AdminUtils::sudo_set_max_epochs_per_block(non_root, to_be_set),
            DispatchError::BadOrigin
        );
        assert_eq!(SubtensorModule::get_max_epochs_per_block(), init_value);

        // Zero is rejected by the `>= 1` guard (a zero cap would halt all subnet epochs).
        assert_noop!(
            AdminUtils::sudo_set_max_epochs_per_block(root.clone(), 0u8),
            Error::<Test>::ValueNotInBounds
        );
        assert_eq!(SubtensorModule::get_max_epochs_per_block(), init_value);

        // Root succeeds: storage is updated and the event is emitted.
        assert_ok!(AdminUtils::sudo_set_max_epochs_per_block(root, to_be_set));
        assert_eq!(SubtensorModule::get_max_epochs_per_block(), to_be_set);
        System::assert_last_event(Event::MaxEpochsPerBlockSet(to_be_set).into());
    });
}

#[test]
fn test_sudo_set_max_epochs_per_block_changes_deferrals() {
    new_test_ext().execute_with(|| {
        let root = RuntimeOrigin::root();

        // Create several subnets and force each to be "due this block".
        let created: u16 = 4;
        for i in 0..created {
            let netuid = NetUid::from(i + 1);
            add_network(netuid, 100 /*tempo*/);
            pallet_subtensor::PendingEpochAt::<Test>::insert(netuid, 1);
        }

        let block = SubtensorModule::get_current_block_as_u64();
        let subnets: Vec<NetUid> = SubtensorModule::get_all_subnet_netuids()
            .into_iter()
            .filter(|x| *x != NetUid::ROOT)
            .collect();
        let due = subnets
            .iter()
            .filter(|n| SubtensorModule::should_run_epoch(**n, block))
            .count();
        assert!(due >= created as usize);

        // Tight cap (1): every due subnet beyond the first is deferred.
        assert_ok!(AdminUtils::sudo_set_max_epochs_per_block(root.clone(), 1u8));
        let deferred_tight = SubtensorModule::epochs_deferred_this_block(&subnets, block).len();
        assert_eq!(deferred_tight, due.saturating_sub(1));

        // Raising the cap above the due count clears all deferrals — proving the
        // admin-set cap directly drives which epochs are deferred.
        assert_ok!(AdminUtils::sudo_set_max_epochs_per_block(
            root,
            (due as u8).saturating_add(2)
        ));
        let deferred_loose = SubtensorModule::epochs_deferred_this_block(&subnets, block).len();
        assert_eq!(deferred_loose, 0);
        assert!(
            deferred_loose < deferred_tight,
            "raising MaxEpochsPerBlock must defer fewer epochs"
        );
    });
}

#[test]
fn test_sudo_set_dissolve_network_schedule_duration() {
    new_test_ext().execute_with(|| {
        // Arrange
        let root = RuntimeOrigin::root();
        let non_root = RuntimeOrigin::signed(U256::from(1));
        let new_duration = 200u32.into();

        // Act & Assert: Non-root account should fail
        assert_noop!(
            AdminUtils::sudo_set_dissolve_network_schedule_duration(non_root, new_duration),
            DispatchError::BadOrigin
        );

        // Act: Root account should succeed
        assert_ok!(AdminUtils::sudo_set_dissolve_network_schedule_duration(
            root.clone(),
            new_duration
        ));

        // Assert: Check if the duration was actually set
        assert_eq!(
            pallet_subtensor::DissolveNetworkScheduleDuration::<Test>::get(),
            new_duration
        );

        // Act & Assert: Setting the same value again should succeed (idempotent operation)
        assert_ok!(AdminUtils::sudo_set_dissolve_network_schedule_duration(
            root,
            new_duration
        ));

        // You might want to check for events here if your pallet emits them
        System::assert_last_event(Event::DissolveNetworkScheduleDurationSet(new_duration).into());
    });
}

#[test]
fn sudo_set_commit_reveal_weights_interval() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);

        let too_high = 101;
        assert_err!(
            AdminUtils::sudo_set_commit_reveal_weights_interval(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                too_high
            ),
            pallet_subtensor::Error::<Test>::RevealPeriodTooLarge
        );

        let to_be_set = 55;
        let init_value = SubtensorModule::get_reveal_period(netuid);

        assert_ok!(AdminUtils::sudo_set_commit_reveal_weights_interval(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));

        assert!(init_value != to_be_set);
        assert_eq!(SubtensorModule::get_reveal_period(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_root_sets_evm_chain_id() {
    new_test_ext().execute_with(|| {
        let chain_id: u64 = 945;
        assert_eq!(pallet_evm_chain_id::ChainId::<Test>::get(), 0);

        assert_ok!(AdminUtils::sudo_set_evm_chain_id(
            <<Test as Config>::RuntimeOrigin>::root(),
            chain_id
        ));

        assert_eq!(pallet_evm_chain_id::ChainId::<Test>::get(), chain_id);
    });
}

#[test]
fn test_sudo_non_root_cannot_set_evm_chain_id() {
    new_test_ext().execute_with(|| {
        let chain_id: u64 = 945;
        assert_eq!(pallet_evm_chain_id::ChainId::<Test>::get(), 0);

        assert_eq!(
            AdminUtils::sudo_set_evm_chain_id(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(0)),
                chain_id
            ),
            Err(DispatchError::BadOrigin)
        );

        assert_eq!(pallet_evm_chain_id::ChainId::<Test>::get(), 0);
    });
}

#[test]
fn test_schedule_grandpa_change() {
    new_test_ext().execute_with(|| {
        assert_eq!(Grandpa::grandpa_authorities(), vec![]);
        pallet_grandpa::CurrentSetId::<Test>::put(3);

        let bob: GrandpaId = ed25519::Pair::from_legacy_string("//Bob", None)
            .public()
            .to_raw()
            .into();

        assert_noop!(
            AdminUtils::schedule_grandpa_change(
                RuntimeOrigin::root(),
                vec![(bob.clone(), 1)],
                41,
                None
            ),
            crate::Error::<Test>::GrandpaChangeDelayMustBeZero
        );
        assert_eq!(Grandpa::current_set_id(), 3);

        assert_ok!(AdminUtils::schedule_grandpa_change(
            RuntimeOrigin::root(),
            vec![(bob.clone(), 1)],
            0,
            None
        ));

        // CurrentSetId remains at 3 until Grandpa::on_finalize enacts the change (#7).
        assert_eq!(Grandpa::current_set_id(), 3);
        assert_noop!(
            AdminUtils::schedule_grandpa_change(
                RuntimeOrigin::root(),
                vec![(bob.clone(), 1)],
                0,
                None
            ),
            pallet_grandpa::Error::<Test>::ChangePending
        );
        assert_eq!(Grandpa::current_set_id(), 3);

        Grandpa::on_finalize(System::block_number());

        assert_eq!(Grandpa::grandpa_authorities(), vec![(bob, 1)]);
        assert_eq!(Grandpa::current_set_id(), 4);
    });
}

#[test]
fn grandpa_set_id_overflow_does_not_schedule_change() {
    new_test_ext().execute_with(|| {
        pallet_grandpa::CurrentSetId::<Test>::put(u64::MAX);
        let bob: GrandpaId = ed25519::Pair::from_legacy_string("//Bob", None)
            .public()
            .to_raw()
            .into();

        assert_noop!(
            AdminUtils::schedule_grandpa_change(RuntimeOrigin::root(), vec![(bob, 1)], 0, None),
            sp_runtime::ArithmeticError::Overflow
        );
        assert!(!pallet_grandpa::PendingChange::<Test>::exists());
        assert_eq!(Grandpa::current_set_id(), u64::MAX);
    });
}

#[test]
fn test_sudo_toggle_evm_precompile() {
    new_test_ext().execute_with(|| {
        let precompile_id = crate::PrecompileEnum::BalanceTransfer;
        let initial_enabled = PrecompileEnable::<Test>::get(precompile_id);
        assert!(initial_enabled); // Assuming the default is true

        run_to_block(1);

        assert_eq!(
            AdminUtils::sudo_toggle_evm_precompile(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(0)),
                precompile_id,
                false
            ),
            Err(DispatchError::BadOrigin)
        );

        assert_ok!(AdminUtils::sudo_toggle_evm_precompile(
            RuntimeOrigin::root(),
            precompile_id,
            false
        ));

        assert_eq!(
            System::events()
                .iter()
                .filter(|r| r.event
                    == RuntimeEvent::AdminUtils(crate::Event::PrecompileUpdated {
                        precompile_id,
                        enabled: false
                    }))
                .count(),
            1
        );

        let updated_enabled = PrecompileEnable::<Test>::get(precompile_id);
        assert!(!updated_enabled);

        run_to_block(2);

        assert_ok!(AdminUtils::sudo_toggle_evm_precompile(
            RuntimeOrigin::root(),
            precompile_id,
            false
        ));

        // no event without status change
        assert_eq!(
            System::events()
                .iter()
                .filter(|r| r.event
                    == RuntimeEvent::AdminUtils(crate::Event::PrecompileUpdated {
                        precompile_id,
                        enabled: false
                    }))
                .count(),
            0
        );

        assert_ok!(AdminUtils::sudo_toggle_evm_precompile(
            RuntimeOrigin::root(),
            precompile_id,
            true
        ));

        let final_enabled = PrecompileEnable::<Test>::get(precompile_id);
        assert!(final_enabled);
    });
}

#[test]
fn test_sudo_root_sets_subnet_moving_alpha() {
    new_test_ext().execute_with(|| {
        let alpha: I96F32 = I96F32::saturating_from_num(0.5);
        let initial = pallet_subtensor::SubnetMovingAlpha::<Test>::get();
        assert!(initial != alpha);

        assert_ok!(AdminUtils::sudo_set_subnet_moving_alpha(
            <<Test as Config>::RuntimeOrigin>::root(),
            alpha
        ));

        assert_eq!(pallet_subtensor::SubnetMovingAlpha::<Test>::get(), alpha);
    });
}

#[test]
fn test_sets_a_lower_value_clears_small_nominations() {
    new_test_ext().execute_with(|| {
        let hotkey: U256 = U256::from(3);
        let owner_coldkey: U256 = U256::from(1);
        let staker_coldkey: U256 = U256::from(2);

        let initial_nominator_min_required_stake = 10;
        let nominator_min_required_stake_0 = 5;
        let nominator_min_required_stake_1 = 20;

        assert!(nominator_min_required_stake_0 < nominator_min_required_stake_1);
        assert!(nominator_min_required_stake_0 < initial_nominator_min_required_stake);

        let to_stake = initial_nominator_min_required_stake + 1;

        assert!(to_stake > initial_nominator_min_required_stake);
        assert!(to_stake > nominator_min_required_stake_0); // Should stay when set
        assert!(to_stake < nominator_min_required_stake_1); // Should be removed when set

        // ---- FIX: fund accounts so burn-based registration + staking doesn't fail.
        let funds: u64 = 1_000_000_000_000_000; // 1,000,000 TAO (in RAO)
        let _ = Balances::deposit_creating(&owner_coldkey, Balance::from(funds));
        let _ = Balances::deposit_creating(&staker_coldkey, Balance::from(funds));
        let _ = Balances::deposit_creating(&hotkey, Balance::from(funds)); // defensive

        // Create network
        let netuid = NetUid::from(2);
        add_network(netuid, 10);

        // Register a neuron
        register_ok_neuron(netuid, hotkey, owner_coldkey, 0);

        let default_min_stake = pallet_subtensor::DefaultMinStake::<Test>::get();
        assert_ok!(AdminUtils::sudo_set_nominator_min_required_stake(
            RuntimeOrigin::root(),
            initial_nominator_min_required_stake
        ));
        assert_eq!(
            SubtensorModule::get_nominator_min_required_stake(),
            initial_nominator_min_required_stake * default_min_stake.to_u64() / 1_000_000
        );

        // Stake to the hotkey as staker_coldkey
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &staker_coldkey,
            netuid,
            to_stake.into(),
        );

        let default_min_stake = pallet_subtensor::DefaultMinStake::<Test>::get();
        assert_ok!(AdminUtils::sudo_set_nominator_min_required_stake(
            RuntimeOrigin::root(),
            nominator_min_required_stake_0
        ));
        assert_eq!(
            SubtensorModule::get_nominator_min_required_stake(),
            nominator_min_required_stake_0 * default_min_stake.to_u64() / 1_000_000
        );

        // Check this nomination is not cleared
        assert!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &staker_coldkey,
                netuid
            ) > 0.into()
        );

        assert_ok!(AdminUtils::sudo_set_nominator_min_required_stake(
            RuntimeOrigin::root(),
            nominator_min_required_stake_1
        ));
        assert_eq!(
            SubtensorModule::get_nominator_min_required_stake(),
            nominator_min_required_stake_1 * default_min_stake.to_u64() / 1_000_000
        );

        // Check this nomination is cleared
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &staker_coldkey,
                netuid
            ),
            0.into()
        );
    });
}

// cargo test --package pallet-admin-utils --lib -- tests::test_sudo_set_ema_halving --exact --show-output
#[test]
fn test_sudo_set_ema_halving() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u64 = 10;
        add_network(netuid, 10);

        let value_before: u64 = pallet_subtensor::EMAPriceHalvingBlocks::<Test>::get(netuid);
        assert_eq!(
            AdminUtils::sudo_set_ema_price_halving_period(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        let value_after_0: u64 = pallet_subtensor::EMAPriceHalvingBlocks::<Test>::get(netuid);
        assert_eq!(value_after_0, value_before);

        let owner = U256::from(10);
        pallet_subtensor::SubnetOwner::<Test>::insert(netuid, owner);
        assert_eq!(
            AdminUtils::sudo_set_ema_price_halving_period(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );
        let value_after_1: u64 = pallet_subtensor::EMAPriceHalvingBlocks::<Test>::get(netuid);
        assert_eq!(value_after_1, value_before);
        assert_ok!(AdminUtils::sudo_set_ema_price_halving_period(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        let value_after_2: u64 = pallet_subtensor::EMAPriceHalvingBlocks::<Test>::get(netuid);
        assert_eq!(value_after_2, to_be_set);
    });
}

// cargo test --package pallet-admin-utils --lib -- tests::test_set_sn_owner_hotkey --exact --show-output
#[test]
fn test_set_sn_owner_hotkey_owner() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let hotkey: U256 = U256::from(3);
        let bad_origin_coldkey: U256 = U256::from(4);
        add_network(netuid, 10);

        let owner = U256::from(10);
        pallet_subtensor::SubnetOwner::<Test>::insert(netuid, owner);

        // Non-owner and non-root cannot set the sn owner hotkey
        frame_support::assert_err_ignore_postinfo!(
            AdminUtils::sudo_set_sn_owner_hotkey(
                <<Test as Config>::RuntimeOrigin>::signed(bad_origin_coldkey),
                netuid,
                hotkey
            ),
            DispatchError::BadOrigin
        );

        // SN owner can set the hotkey
        assert_ok!(AdminUtils::sudo_set_sn_owner_hotkey(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            hotkey
        ));

        // Check the value
        let actual_hotkey = pallet_subtensor::SubnetOwnerHotkey::<Test>::get(netuid);
        assert_eq!(actual_hotkey, hotkey);

        // Cannot set again (rate limited)
        frame_support::assert_err_ignore_postinfo!(
            AdminUtils::sudo_set_sn_owner_hotkey(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                hotkey
            ),
            pallet_subtensor::Error::<Test>::TxRateLimitExceeded
        );
    });
}

// cargo test --package pallet-admin-utils --lib -- tests::test_set_sn_owner_hotkey_root --exact --show-output
#[test]
fn test_set_sn_owner_hotkey_root() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let hotkey: U256 = U256::from(3);
        add_network(netuid, 10);

        let owner = U256::from(10);
        pallet_subtensor::SubnetOwner::<Test>::insert(netuid, owner);

        // Root can set the hotkey
        assert_ok!(AdminUtils::sudo_set_sn_owner_hotkey(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            hotkey
        ));

        // Check the value
        let actual_hotkey = pallet_subtensor::SubnetOwnerHotkey::<Test>::get(netuid);
        assert_eq!(actual_hotkey, hotkey);
    });
}

#[test]
fn test_sudo_set_bonds_reset_enabled() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: bool = true;
        let sn_owner = U256::from(1);
        add_network(netuid, 10);
        let init_value: bool = SubtensorModule::get_bonds_reset(netuid);

        assert_eq!(
            AdminUtils::sudo_set_bonds_reset_enabled(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );

        assert_ok!(AdminUtils::sudo_set_bonds_reset_enabled(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_bonds_reset(netuid), to_be_set);
        assert_ne!(SubtensorModule::get_bonds_reset(netuid), init_value);

        pallet_subtensor::SubnetOwner::<Test>::insert(netuid, sn_owner);

        assert_ok!(AdminUtils::sudo_set_bonds_reset_enabled(
            <<Test as Config>::RuntimeOrigin>::signed(sn_owner),
            netuid,
            !to_be_set
        ));
        assert_eq!(SubtensorModule::get_bonds_reset(netuid), !to_be_set);
    });
}

#[test]
fn test_sudo_set_yuma3_enabled() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: bool = false;
        let sn_owner = U256::from(1);
        add_network(netuid, 10);
        let init_value: bool = SubtensorModule::get_yuma3_enabled(netuid);

        assert_eq!(
            AdminUtils::sudo_set_yuma3_enabled(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                to_be_set
            ),
            Err(DispatchError::BadOrigin)
        );

        assert_ok!(AdminUtils::sudo_set_yuma3_enabled(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_yuma3_enabled(netuid), to_be_set);
        assert_ne!(SubtensorModule::get_yuma3_enabled(netuid), init_value);

        pallet_subtensor::SubnetOwner::<Test>::insert(netuid, sn_owner);

        assert_ok!(AdminUtils::sudo_set_yuma3_enabled(
            <<Test as Config>::RuntimeOrigin>::signed(sn_owner),
            netuid,
            !to_be_set
        ));
        assert_eq!(SubtensorModule::get_yuma3_enabled(netuid), !to_be_set);
    });
}

#[test]
fn test_sudo_set_commit_reveal_version() {
    new_test_ext().execute_with(|| {
        add_network(NetUid::from(1), 10);

        let to_be_set: u16 = 5;
        let init_value: u16 = SubtensorModule::get_commit_reveal_weights_version();

        assert_ok!(AdminUtils::sudo_set_commit_reveal_version(
            <<Test as Config>::RuntimeOrigin>::root(),
            to_be_set
        ));

        assert!(init_value != to_be_set);
        assert_eq!(
            SubtensorModule::get_commit_reveal_weights_version(),
            to_be_set
        );
    });
}

#[test]
fn test_sudo_set_admin_freeze_window_and_rate() {
    new_test_ext().execute_with(|| {
        // Non-root fails
        assert_eq!(
            AdminUtils::sudo_set_admin_freeze_window(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                7
            ),
            Err(DispatchError::BadOrigin)
        );
        // Root succeeds
        assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
            <<Test as Config>::RuntimeOrigin>::root(),
            7
        ));
        assert_eq!(pallet_subtensor::AdminFreezeWindow::<Test>::get(), 7);

        // Owner hyperparam tempos setter
        assert_eq!(
            AdminUtils::sudo_set_owner_hparam_rate_limit(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                5
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_ok!(AdminUtils::sudo_set_owner_hparam_rate_limit(
            <<Test as Config>::RuntimeOrigin>::root(),
            5
        ));
        assert_eq!(pallet_subtensor::OwnerHyperparamRateLimit::<Test>::get(), 5);
    });
}

#[test]
fn test_freeze_window_blocks_root_and_owner() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let tempo: u16 = 10;
        // Create subnet with tempo 10
        add_network(netuid, tempo);
        // Set freeze window to 3 blocks
        assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
            <<Test as Config>::RuntimeOrigin>::root(),
            3
        ));
        // Pin the state-based scheduler so the next auto-epoch lands at
        // `LastEpochBlock + tempo`. Freeze window covers blocks (next_auto - 3, next_auto].
        pallet_subtensor::LastEpochBlock::<Test>::insert(netuid, 0);
        let next_auto = tempo as u64;
        // Advance to a block inside the freeze window (remaining < 3).
        run_to_block(next_auto - 2);

        // Root should be blocked during freeze window
        assert_noop!(
            AdminUtils::sudo_set_min_burn(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                123.into()
            ),
            SubtensorError::<Test>::AdminActionProhibitedDuringWeightsWindow
        );

        // Owner should be blocked during freeze window as well
        // Set owner
        let owner: U256 = U256::from(9);
        SubnetOwner::<Test>::insert(netuid, owner);
        assert_noop!(
            AdminUtils::sudo_set_commit_reveal_weights_interval(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                77
            ),
            SubtensorError::<Test>::AdminActionProhibitedDuringWeightsWindow
        );
    });
}

#[test]
fn test_sudo_set_min_burn() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set = TaoBalance::from(1_000_000);
        add_network(netuid, 10);
        let init_value = SubtensorModule::get_min_burn(netuid);

        // Simple case
        assert_ok!(AdminUtils::sudo_set_min_burn(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            TaoBalance::from(to_be_set)
        ));
        assert_ne!(SubtensorModule::get_min_burn(netuid), init_value);
        assert_eq!(SubtensorModule::get_min_burn(netuid), to_be_set);

        // Unknown subnet
        assert_err!(
            AdminUtils::sudo_set_min_burn(
                <<Test as Config>::RuntimeOrigin>::root(),
                NetUid::from(42),
                TaoBalance::from(to_be_set)
            ),
            Error::<Test>::SubnetDoesNotExist
        );

        // Non subnet owner
        assert_err!(
            AdminUtils::sudo_set_min_burn(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                TaoBalance::from(to_be_set)
            ),
            DispatchError::BadOrigin
        );

        // Above upper bound
        assert_err!(
            AdminUtils::sudo_set_min_burn(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                <Test as pallet_subtensor::Config>::MinBurnUpperBound::get() + 1.into()
            ),
            Error::<Test>::ValueNotInBounds
        );

        // Above max burn
        assert_err!(
            AdminUtils::sudo_set_min_burn(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                SubtensorModule::get_max_burn(netuid) + 1.into()
            ),
            Error::<Test>::ValueNotInBounds
        );
    });
}

#[test]
fn test_owner_hyperparam_update_rate_limit_enforced() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);
        // Set owner
        let owner: U256 = U256::from(5);
        SubnetOwner::<Test>::insert(netuid, owner);

        // Set tempo to 1 so owner hyperparam RL = 2 tempos = 2 blocks
        SubtensorModule::set_tempo_unchecked(netuid, 1);
        // Disable admin freeze window to avoid blocking on small tempo
        assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
            <<Test as Config>::RuntimeOrigin>::root(),
            0
        ));

        // First update succeeds
        assert_ok!(AdminUtils::sudo_set_commit_reveal_weights_interval(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            11
        ));
        // Immediate second update fails due to TxRateLimitExceeded
        assert_noop!(
            AdminUtils::sudo_set_commit_reveal_weights_interval(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                12
            ),
            SubtensorError::<Test>::TxRateLimitExceeded
        );

        // Advance less than limit still fails
        run_to_block(SubtensorModule::get_current_block_as_u64() + 1);
        assert_noop!(
            AdminUtils::sudo_set_commit_reveal_weights_interval(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                13
            ),
            SubtensorError::<Test>::TxRateLimitExceeded
        );

        // Advance one more block to pass the limit; should succeed
        run_to_block(SubtensorModule::get_current_block_as_u64() + 1);
        assert_ok!(AdminUtils::sudo_set_commit_reveal_weights_interval(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            14
        ));
    });
}

// Verifies that owner hyperparameter rate limit is enforced based on tempo (2 tempos).
#[test]
fn test_hyperparam_rate_limit_enforced_by_tempo() {
    new_test_ext().execute_with(|| {
        // Setup subnet and owner
        let netuid = NetUid::from(42);
        add_network(netuid, 10);
        let owner: U256 = U256::from(77);
        SubnetOwner::<Test>::insert(netuid, owner);

        // Set tempo to 1 so RL = 2 blocks
        SubtensorModule::set_tempo_unchecked(netuid, 1);
        // Disable admin freeze window to avoid blocking on small tempo
        assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
            <<Test as Config>::RuntimeOrigin>::root(),
            0
        ));

        // First owner update should succeed
        assert_ok!(AdminUtils::sudo_set_commit_reveal_weights_interval(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            1
        ));

        // Immediate second update should fail due to tempo-based RL
        assert_noop!(
            AdminUtils::sudo_set_commit_reveal_weights_interval(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                2
            ),
            SubtensorError::<Test>::TxRateLimitExceeded
        );

        // Advance 2 blocks (2 tempos with tempo=1) then succeed
        run_to_block(SubtensorModule::get_current_block_as_u64() + 2);
        assert_ok!(AdminUtils::sudo_set_commit_reveal_weights_interval(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            3
        ));
    });
}

// Verifies owner hyperparameters are rate-limited independently per parameter.
// Setting one hyperparameter should not block setting a different hyperparameter
// during the same rate-limit window, but it should still block itself.
#[test]
fn test_owner_hyperparam_rate_limit_independent_per_param() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(7);
        add_network(netuid, 10);

        // Set subnet owner
        let owner: U256 = U256::from(123);
        SubnetOwner::<Test>::insert(netuid, owner);

        // Use small tempo to make RL short and deterministic (2 blocks when tempo=1)
        SubtensorModule::set_tempo_unchecked(netuid, 1);
        // Disable admin freeze window so it doesn't interfere with small tempo
        assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
            <<Test as Config>::RuntimeOrigin>::root(),
            0
        ));

        // First update to kappa should succeed
        assert_ok!(AdminUtils::sudo_set_commit_reveal_weights_interval(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            10
        ));

        // Immediate second update to the SAME param (kappa) should be blocked by RL
        assert_noop!(
            AdminUtils::sudo_set_commit_reveal_weights_interval(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                11
            ),
            SubtensorError::<Test>::TxRateLimitExceeded
        );

        // Updating a DIFFERENT param (rho) should pass immediately — independent RL key
        assert_ok!(AdminUtils::sudo_set_rho(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            5
        ));

        // kappa should still be blocked until its own RL window passes
        assert_noop!(
            AdminUtils::sudo_set_commit_reveal_weights_interval(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                12
            ),
            SubtensorError::<Test>::TxRateLimitExceeded
        );

        // rho should also be blocked for itself immediately after being set
        assert_noop!(
            AdminUtils::sudo_set_rho(<<Test as Config>::RuntimeOrigin>::signed(owner), netuid, 6),
            SubtensorError::<Test>::TxRateLimitExceeded
        );

        // Advance enough blocks to pass the RL window (2 blocks when tempo=1 and default epochs=2)
        run_to_block(SubtensorModule::get_current_block_as_u64() + 2);

        // Now both hyperparameters can be updated again
        assert_ok!(AdminUtils::sudo_set_commit_reveal_weights_interval(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            13
        ));
        assert_ok!(AdminUtils::sudo_set_rho(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            7
        ));
    });
}

#[test]
fn test_sudo_set_max_burn() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set = TaoBalance::from(100_000_001);
        add_network(netuid, 10);
        let init_value = SubtensorModule::get_max_burn(netuid);

        // Simple case
        assert_ok!(AdminUtils::sudo_set_max_burn(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            TaoBalance::from(to_be_set)
        ));
        assert_ne!(SubtensorModule::get_max_burn(netuid), init_value);
        assert_eq!(SubtensorModule::get_max_burn(netuid), to_be_set);

        // Unknown subnet
        assert_err!(
            AdminUtils::sudo_set_max_burn(
                <<Test as Config>::RuntimeOrigin>::root(),
                NetUid::from(42),
                TaoBalance::from(to_be_set)
            ),
            Error::<Test>::SubnetDoesNotExist
        );

        // Non subnet owner
        assert_err!(
            AdminUtils::sudo_set_max_burn(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                TaoBalance::from(to_be_set)
            ),
            DispatchError::BadOrigin
        );

        // Below lower bound
        assert_err!(
            AdminUtils::sudo_set_max_burn(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                <Test as pallet_subtensor::Config>::MaxBurnLowerBound::get() - 1.into()
            ),
            Error::<Test>::ValueNotInBounds
        );

        // Below min burn
        assert_err!(
            AdminUtils::sudo_set_max_burn(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                SubtensorModule::get_min_burn(netuid) - 1.into()
            ),
            Error::<Test>::ValueNotInBounds
        );
    });
}

#[test]
fn test_sudo_set_mechanism_count() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let ss_count_ok = MaxMechanismCount::<Test>::get();
        let ss_count_bad = MechId::from(u8::from(ss_count_ok) + 1);

        let sn_owner = U256::from(1324);
        add_network(netuid, 10);
        // Set the Subnet Owner
        SubnetOwner::<Test>::insert(netuid, sn_owner);
        MaxAllowedUids::<Test>::insert(netuid, 256_u16);

        assert_eq!(
            AdminUtils::sudo_set_mechanism_count(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                ss_count_ok
            ),
            Err(DispatchError::BadOrigin)
        );
        assert_noop!(
            AdminUtils::sudo_set_mechanism_count(RuntimeOrigin::root(), netuid, ss_count_bad),
            pallet_subtensor::Error::<Test>::InvalidValue
        );
        assert_noop!(
            AdminUtils::sudo_set_mechanism_count(RuntimeOrigin::root(), netuid, ss_count_ok),
            pallet_subtensor::Error::<Test>::TooManyUIDsPerMechanism
        );

        // Reduce max UIDs to 128
        MaxAllowedUids::<Test>::insert(netuid, 128_u16);
        assert_ok!(AdminUtils::sudo_set_mechanism_count(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            ss_count_ok
        ));

        assert_ok!(AdminUtils::sudo_set_mechanism_count(
            <<Test as Config>::RuntimeOrigin>::signed(sn_owner),
            netuid,
            ss_count_ok
        ));
    });
}

#[test]
fn test_sudo_set_owner_cut_enabled_is_deprecated() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(11);
        let owner = U256::from(1234);

        add_network(netuid, 10);
        SubnetOwner::<Test>::insert(netuid, owner);
        SubtensorModule::set_subnet_emission_weights_unchecked(
            netuid,
            SubtensorModule::emission_weights_with_owner(pallet_subtensor::emission_fraction(
                10, 100,
            )),
        );

        assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
            <<Test as Config>::RuntimeOrigin>::root(),
            0
        ));

        assert!(SubtensorModule::get_owner_cut_enabled(netuid));
        assert_noop!(
            AdminUtils::sudo_set_owner_cut_enabled(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                false
            ),
            Error::<Test>::Deprecated
        );
        assert_noop!(
            AdminUtils::sudo_set_owner_cut_enabled(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                false
            ),
            Error::<Test>::Deprecated
        );
        assert!(SubtensorModule::get_owner_cut_enabled(netuid));
    });
}

#[test]
fn test_sudo_set_owner_cut_auto_lock_enabled() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(11);
        let owner = U256::from(1234);
        let non_owner = U256::from(4321);
        let call = RuntimeCall::AdminUtils(crate::Call::sudo_set_owner_cut_auto_lock_enabled {
            netuid,
            enabled: true,
        });

        add_network(netuid, 10);
        SubnetOwner::<Test>::insert(netuid, owner);

        assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
            <<Test as Config>::RuntimeOrigin>::root(),
            0
        ));

        let dispatch_info = call.get_dispatch_info();
        assert_eq!(dispatch_info.pays_fee, Pays::Yes);

        assert!(!SubtensorModule::get_owner_cut_auto_lock_enabled(netuid));
        assert_noop!(
            AdminUtils::sudo_set_owner_cut_auto_lock_enabled(
                <<Test as Config>::RuntimeOrigin>::signed(non_owner),
                netuid,
                true
            ),
            DispatchError::BadOrigin
        );

        assert_ok!(AdminUtils::sudo_set_owner_cut_auto_lock_enabled(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            false
        ));
        assert!(!SubtensorModule::get_owner_cut_auto_lock_enabled(netuid));

        assert_ok!(AdminUtils::sudo_set_owner_cut_auto_lock_enabled(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            true
        ));
        assert!(SubtensorModule::get_owner_cut_auto_lock_enabled(netuid));
    });
}

// cargo test --package pallet-admin-utils --lib -- tests::test_sudo_set_mechanism_count_and_emissions --exact --show-output
#[test]
fn test_sudo_set_mechanism_count_and_emissions() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let ss_count_ok = MechId::from(2);

        let sn_owner = U256::from(1324);
        add_network(netuid, 10);
        // Set the Subnet Owner
        SubnetOwner::<Test>::insert(netuid, sn_owner);
        MaxMechanismCount::<Test>::set(MechId::from(2));
        MaxAllowedUids::<Test>::set(netuid, 128_u16);

        assert_ok!(AdminUtils::sudo_set_mechanism_count(
            <<Test as Config>::RuntimeOrigin>::signed(sn_owner),
            netuid,
            ss_count_ok
        ));

        // Cannot set emission split with wrong number of entries
        // With two mechanisms the size of the split vector should be 2, not 3
        assert_noop!(
            AdminUtils::sudo_set_mechanism_emission_split(
                <<Test as Config>::RuntimeOrigin>::signed(sn_owner),
                netuid,
                Some(vec![0xFFFF / 5 * 2, 0xFFFF / 5 * 2, 0xFFFF / 5])
            ),
            pallet_subtensor::Error::<Test>::InvalidValue
        );

        // Cannot set emission split with wrong total of entries
        // Split vector entries should sum up to exactly 0xFFFF
        assert_noop!(
            AdminUtils::sudo_set_mechanism_emission_split(
                <<Test as Config>::RuntimeOrigin>::signed(sn_owner),
                netuid,
                Some(vec![0xFFFF / 5 * 4, 0xFFFF / 5 - 1])
            ),
            pallet_subtensor::Error::<Test>::InvalidValue
        );

        // Can set good split ok
        // We also verify here that it can happen in the same block as setting mechanism counts
        // or soon, without rate limiting
        assert_ok!(AdminUtils::sudo_set_mechanism_emission_split(
            <<Test as Config>::RuntimeOrigin>::signed(sn_owner),
            netuid,
            Some(vec![0xFFFF / 5, 0xFFFF / 5 * 4])
        ));

        // Cannot set it again due to rate limits
        assert_noop!(
            AdminUtils::sudo_set_mechanism_emission_split(
                <<Test as Config>::RuntimeOrigin>::signed(sn_owner),
                netuid,
                Some(vec![0xFFFF / 5 * 4, 0xFFFF / 5])
            ),
            pallet_subtensor::Error::<Test>::TxRateLimitExceeded
        );
    });
}

#[test]
fn test_trim_to_max_allowed_uids() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let sn_owner = U256::from(1);
        let sn_owner_hotkey1 = U256::from(2);

        add_network(netuid, 10);
        SubnetOwner::<Test>::insert(netuid, sn_owner);
        SubnetOwnerHotkey::<Test>::insert(netuid, sn_owner_hotkey1);

        MaxRegistrationsPerBlock::<Test>::insert(netuid, 256);
        TargetRegistrationsPerInterval::<Test>::insert(netuid, 256);
        ImmuneOwnerUidsLimit::<Test>::insert(netuid, 2);
        // We set a low value here to make testing easier
        MinAllowedUids::<Test>::set(netuid, 4);
        // We define 4 mechanisms
        let mechanism_count = MechId::from(4);
        MechanismCountCurrent::<Test>::insert(netuid, mechanism_count);

        // Add some neurons (fund accounts + step blocks between regs).
        let max_n: u16 = 16;
        for i in 1..=max_n {
            let n: u64 = (i as u64) * 1000;
            let hotkey = U256::from(n);
            let coldkey = U256::from(n + i as u64);

            let funds: u64 = 1_000_000_000_000_000; // 1,000,000 TAO (in RAO)
            let _ = Balances::deposit_creating(&coldkey, Balance::from(funds));
            let _ = Balances::deposit_creating(&hotkey, Balance::from(funds)); // defensive

            register_ok_neuron(netuid, hotkey, coldkey, 0);
            step_block(1);
        }

        // Run some blocks to ensure stake weights are set and that we are past the immunity period
        // for all neurons
        let immunity_period: u64 = ImmunityPeriod::<Test>::get(netuid).into();
        let current_block: u64 = frame_system::Pallet::<Test>::block_number().into();
        run_to_block(current_block + immunity_period + 1);

        // Set some randomized values that we can keep track of
        let values = vec![
            17u16, 42u16, 8u16, 56u16, 23u16, 91u16,
            34u16, // uid 6 (34) will be forced-immune below
            77u16, 12u16, 65u16, 3u16, 88u16, 29u16, 51u16, 74u16, 39u16,
        ];
        let bool_values = vec![
            false, false, false, true, false, true, true, true, false, true, false, true, false,
            true, true, false,
        ];
        let alpha_values = values.iter().map(|&v| (v as u64).into()).collect();
        let u64_values: Vec<u64> = values.iter().map(|&v| v as u64).collect();
        let per_values: Vec<PerU16> = values.iter().map(|&v| PerU16::from_parts(v)).collect();

        Emission::<Test>::set(netuid, alpha_values);
        Consensus::<Test>::insert(netuid, per_values.clone());
        Dividends::<Test>::insert(netuid, per_values.clone());
        ValidatorTrust::<Test>::insert(netuid, per_values.clone());
        StakeWeight::<Test>::insert(netuid, values.clone());
        ValidatorPermit::<Test>::insert(netuid, bool_values.clone());
        Active::<Test>::insert(netuid, bool_values);

        for mecid in 0..mechanism_count.into() {
            let netuid_index =
                SubtensorModule::get_mechanism_storage_index(netuid, MechId::from(mecid));
            Incentive::<Test>::insert(netuid_index, per_values.clone());
            LastUpdate::<Test>::insert(netuid_index, u64_values.clone());
        }

        // Make UID 6 temporally immune so it cannot be trimmed even though it's not a top-8 emitter.
        let now = frame_system::Pallet::<Test>::block_number();
        BlockAtRegistration::<Test>::set(netuid, 6, now);

        // Set some evm addresses (include both kept + trimmed uids). Go through the normal
        // setter so both the forward map and the reverse index are populated, exactly as the
        // association extrinsic does in production.
        let evm_addr_uid6 = sp_core::H160::from_slice(b"12345678901234567891");
        let evm_addr_uid10 = sp_core::H160::from_slice(b"12345678901234567892");
        let evm_addr_uid12 = sp_core::H160::from_slice(b"12345678901234567893");
        let evm_addr_uid14 = sp_core::H160::from_slice(b"12345678901234567894");
        SubtensorModule::set_associated_evm_address(netuid, 6, evm_addr_uid6, now);
        SubtensorModule::set_associated_evm_address(netuid, 10, evm_addr_uid10, now);
        SubtensorModule::set_associated_evm_address(netuid, 12, evm_addr_uid12, now);
        SubtensorModule::set_associated_evm_address(netuid, 14, evm_addr_uid14, now);

        // Populate Weights and Bonds storage items to test trimming
        for uid in 0..max_n {
            let mut weights = Vec::new();
            let mut bonds = Vec::new();

            // Add connections to all other uids, including those that will be trimmed
            for target_uid in 0..max_n {
                if target_uid != uid {
                    let weight_value = (uid + target_uid) % 1000;
                    let bond_value = (uid * target_uid) % 1000;
                    weights.push((target_uid, weight_value));
                    bonds.push((target_uid, bond_value));
                }
            }

            for mecid in 0..mechanism_count.into() {
                let netuid_index =
                    SubtensorModule::get_mechanism_storage_index(netuid, MechId::from(mecid));
                Weights::<Test>::insert(netuid_index, uid, weights.clone());
                Bonds::<Test>::insert(netuid_index, uid, bonds.clone());
            }
        }

        // Normal case
        let new_max_n = 8;
        assert_ok!(AdminUtils::sudo_trim_to_max_allowed_uids(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            new_max_n
        ));

        // Ensure the max allowed uids has been set correctly
        assert_eq!(MaxAllowedUids::<Test>::get(netuid), new_max_n);

        // Ensure the emission has been trimmed correctly and compressed to the left
        assert_eq!(
            Emission::<Test>::get(netuid),
            vec![
                56.into(),
                91.into(),
                34.into(),
                77.into(),
                65.into(),
                88.into(),
                51.into(),
                74.into()
            ]
        );

        // Ensure rest of (active) storage has been trimmed correctly
        let expected_values: Vec<u16> = vec![56, 91, 34, 77, 65, 88, 51, 74];
        let expected_per_values: Vec<PerU16> = expected_values
            .iter()
            .map(|&v| PerU16::from_parts(v))
            .collect();
        let expected_bools = vec![true, true, true, true, true, true, true, true];
        let expected_u64_values = vec![56, 91, 34, 77, 65, 88, 51, 74];

        assert_eq!(Active::<Test>::get(netuid), expected_bools);
        assert_eq!(Consensus::<Test>::get(netuid), expected_per_values);
        assert_eq!(Dividends::<Test>::get(netuid), expected_per_values);
        assert_eq!(ValidatorTrust::<Test>::get(netuid), expected_per_values);
        assert_eq!(ValidatorPermit::<Test>::get(netuid), expected_bools);
        assert_eq!(StakeWeight::<Test>::get(netuid), expected_values);

        for mecid in 0..mechanism_count.into() {
            let netuid_index =
                SubtensorModule::get_mechanism_storage_index(netuid, MechId::from(mecid));
            assert_eq!(Incentive::<Test>::get(netuid_index), expected_per_values);
            assert_eq!(LastUpdate::<Test>::get(netuid_index), expected_u64_values);
        }

        // Ensure trimmed uids related storage has been cleared
        for uid in new_max_n..max_n {
            assert!(!Keys::<Test>::contains_key(netuid, uid));
            assert!(!BlockAtRegistration::<Test>::contains_key(netuid, uid));
            assert!(!AssociatedEvmAddress::<Test>::contains_key(netuid, uid));
            for mecid in 0..mechanism_count.into() {
                let netuid_index =
                    SubtensorModule::get_mechanism_storage_index(netuid, MechId::from(mecid));
                assert!(!Weights::<Test>::contains_key(netuid_index, uid));
                assert!(!Bonds::<Test>::contains_key(netuid_index, uid));
            }
        }

        // Ensure trimmed uids hotkey related storage has been cleared
        let trimmed_hotkeys = vec![
            U256::from(1000),
            U256::from(2000),
            U256::from(3000),
            U256::from(5000),
            U256::from(9000),
            U256::from(11000),
            U256::from(13000),
            U256::from(16000),
        ];
        for hotkey in trimmed_hotkeys {
            assert!(!Uids::<Test>::contains_key(netuid, hotkey));
            assert!(!IsNetworkMember::<Test>::contains_key(hotkey, netuid));
            assert!(!LastHotkeyEmissionOnNetuid::<Test>::contains_key(
                hotkey, netuid
            ));
            assert!(!AlphaDividendsPerSubnet::<Test>::contains_key(
                netuid, hotkey
            ));
            assert!(!Axons::<Test>::contains_key(netuid, hotkey));
            assert!(!NeuronCertificates::<Test>::contains_key(netuid, hotkey));
            assert!(!Prometheus::<Test>::contains_key(netuid, hotkey));
        }

        // Ensure trimmed uids weights and bonds connections have been trimmed correctly
        for uid in 0..new_max_n {
            for mecid in 0..mechanism_count.into() {
                let netuid_index =
                    SubtensorModule::get_mechanism_storage_index(netuid, MechId::from(mecid));
                assert!(
                    Weights::<Test>::get(netuid_index, uid)
                        .iter()
                        .all(|(target_uid, _)| *target_uid < new_max_n),
                    "Found a weight with target_uid >= new_max_n"
                );
                assert!(
                    Bonds::<Test>::get(netuid_index, uid)
                        .iter()
                        .all(|(target_uid, _)| *target_uid < new_max_n),
                    "Found a bond with target_uid >= new_max_n"
                );
            }
        }

        // Actual number of neurons on the network updated after trimming
        assert_eq!(SubnetworkN::<Test>::get(netuid), new_max_n);

        // Uids match enumeration order
        for i in 0..new_max_n.into() {
            let hotkey = Keys::<Test>::get(netuid, i);
            let uid = Uids::<Test>::get(netuid, hotkey);
            assert_eq!(uid, Some(i));
        }

        // EVM association have been remapped correctly (uids: 6 -> 2, 14 -> 7)
        assert_eq!(
            AssociatedEvmAddress::<Test>::get(netuid, 2),
            Some((evm_addr_uid6, now))
        );
        assert_eq!(
            AssociatedEvmAddress::<Test>::get(netuid, 7),
            Some((evm_addr_uid14, now))
        );

        // The reverse index has been remapped in place to the new UIDs (6 -> 2, 14 -> 7),
        // without rebuilding it from scratch.
        assert_eq!(
            AssociatedUidsByEvmAddress::<Test>::get(netuid, evm_addr_uid6).into_inner(),
            vec![(2u16, now)]
        );
        assert_eq!(
            AssociatedUidsByEvmAddress::<Test>::get(netuid, evm_addr_uid14).into_inner(),
            vec![(7u16, now)]
        );
        // Trimmed UIDs (10, 12) were dropped from the reverse index entirely.
        assert!(AssociatedUidsByEvmAddress::<Test>::get(netuid, evm_addr_uid10).is_empty());
        assert!(AssociatedUidsByEvmAddress::<Test>::get(netuid, evm_addr_uid12).is_empty());
        // uid_lookup resolves the remapped UID.
        assert_eq!(
            SubtensorModule::uid_lookup(netuid, evm_addr_uid6, u16::MAX),
            vec![(2u16, now)]
        );

        // Non existent subnet
        assert_err!(
            AdminUtils::sudo_trim_to_max_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                NetUid::from(42),
                new_max_n
            ),
            pallet_subtensor::Error::<Test>::SubnetNotExists
        );

        // New max n less than lower bound
        assert_err!(
            AdminUtils::sudo_trim_to_max_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                2
            ),
            pallet_subtensor::Error::<Test>::InvalidValue
        );

        // New max n greater than upper bound
        assert_err!(
            AdminUtils::sudo_trim_to_max_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                SubtensorModule::get_max_allowed_uids(netuid) + 1
            ),
            pallet_subtensor::Error::<Test>::InvalidValue
        );
    });
}

#[test]
fn test_trim_to_max_allowed_uids_too_many_immune() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let sn_owner = U256::from(1);
        add_network(netuid, 10);
        SubnetOwner::<Test>::insert(netuid, sn_owner);
        MaxRegistrationsPerBlock::<Test>::insert(netuid, 256);
        TargetRegistrationsPerInterval::<Test>::insert(netuid, 256);
        ImmuneOwnerUidsLimit::<Test>::insert(netuid, 2);
        MinAllowedUids::<Test>::set(netuid, 2);

        // Add 5 neurons (fund + step blocks between regs)
        let max_n = 5;
        for i in 1..=max_n {
            let n = i * 1000;
            let hotkey = U256::from(n);
            let coldkey = U256::from(n + i);

            let funds: u64 = 1_000_000_000_000_000; // 1,000,000 TAO (in RAO)
            let _ = Balances::deposit_creating(&coldkey, Balance::from(funds));
            let _ = Balances::deposit_creating(&hotkey, Balance::from(funds)); // defensive

            register_ok_neuron(netuid, hotkey, coldkey, 0);
            step_block(1);
        }

        // Run some blocks to ensure stake weights are set
        run_to_block((ImmunityPeriod::<Test>::get(netuid) + 1).into());

        // Set owner immune uids (2 UIDs) by adding them to OwnedHotkeys
        let owner_hotkey1 = U256::from(1000);
        let owner_hotkey2 = U256::from(2000);
        OwnedHotkeys::<Test>::insert(sn_owner, vec![owner_hotkey1, owner_hotkey2]);
        Keys::<Test>::insert(netuid, 0, owner_hotkey1);
        Uids::<Test>::insert(netuid, owner_hotkey1, 0);
        Keys::<Test>::insert(netuid, 1, owner_hotkey2);
        Uids::<Test>::insert(netuid, owner_hotkey2, 1);

        // Set temporally immune uids (2 UIDs) to make total immune count 4 out of 5 (80%)
        // Set their registration block to current block to make them temporally immune
        let current_block = frame_system::Pallet::<Test>::block_number();
        for uid in 2..4 {
            let hotkey = U256::from(uid * 1000 + 1000);
            Keys::<Test>::insert(netuid, uid, hotkey);
            Uids::<Test>::insert(netuid, hotkey, uid);
            BlockAtRegistration::<Test>::insert(netuid, uid, current_block);
        }

        // Try to trim to 4 UIDs - this should fail because 4/4 = 100% immune (>= 80%)
        assert_err!(
            AdminUtils::sudo_trim_to_max_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                4
            ),
            pallet_subtensor::Error::<Test>::TrimmingWouldExceedMaxImmunePercentage
        );

        // Try to trim to 3 UIDs - this should also fail because 4/3 > 80% immune (>= 80%)
        assert_err!(
            AdminUtils::sudo_trim_to_max_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                3
            ),
            pallet_subtensor::Error::<Test>::TrimmingWouldExceedMaxImmunePercentage
        );

        // Now test a scenario where trimming should succeed
        // Remove one immune UID to make it 3 immune out of 4 total
        let uid_to_remove = 3;
        let hotkey_to_remove = U256::from(uid_to_remove * 1000 + 1000);
        #[allow(unknown_lints)]
        Keys::<Test>::remove(netuid, uid_to_remove);
        Uids::<Test>::remove(netuid, hotkey_to_remove);
        BlockAtRegistration::<Test>::remove(netuid, uid_to_remove);

        // Remove another immune UID to make it 2 immune out of 3 total
        let uid_to_remove2 = 2;
        let hotkey_to_remove2 = U256::from(uid_to_remove2 * 1000 + 1000);
        #[allow(unknown_lints)]
        Keys::<Test>::remove(netuid, uid_to_remove2);
        Uids::<Test>::remove(netuid, hotkey_to_remove2);
        BlockAtRegistration::<Test>::remove(netuid, uid_to_remove2);

        // Now we have 2 immune out of 2 total UIDs
        // Try to trim to 1 UID - this should fail because 2/1 is impossible, but the check prevents it
        assert_err!(
            AdminUtils::sudo_trim_to_max_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                1
            ),
            pallet_subtensor::Error::<Test>::InvalidValue
        );
    });
}

#[test]
fn test_sudo_set_min_allowed_uids() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let to_be_set: u16 = 8;
        add_network(netuid, 10);
        MaxRegistrationsPerBlock::<Test>::insert(netuid, 256);
        TargetRegistrationsPerInterval::<Test>::insert(netuid, 256);

        for i in 0..=16 {
            let hotkey = U256::from(i * 1000);
            let coldkey = U256::from(i * 1000 + i);

            let funds: u64 = 1_000_000_000_000_000; // 1,000,000 TAO (in RAO)
            let _ = Balances::deposit_creating(&coldkey, Balance::from(funds));
            let _ = Balances::deposit_creating(&hotkey, Balance::from(funds)); // defensive

            register_ok_neuron(netuid, hotkey, coldkey, 0);
            step_block(1);
        }

        // Normal case
        assert_ok!(AdminUtils::sudo_set_min_allowed_uids(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));
        assert_eq!(SubtensorModule::get_min_allowed_uids(netuid), to_be_set);

        // Non root
        assert_err!(
            AdminUtils::sudo_set_min_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(0)),
                netuid,
                to_be_set
            ),
            DispatchError::BadOrigin
        );

        // Non existent subnet
        assert_err!(
            AdminUtils::sudo_set_min_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                NetUid::from(42),
                to_be_set
            ),
            Error::<Test>::SubnetDoesNotExist
        );

        // Min allowed uids greater than max allowed uids
        assert_err!(
            AdminUtils::sudo_set_min_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                SubtensorModule::get_max_allowed_uids(netuid) + 1
            ),
            Error::<Test>::MinAllowedUidsGreaterThanMaxAllowedUids
        );

        // Min allowed uids greater than current uids
        assert_err!(
            AdminUtils::sudo_set_min_allowed_uids(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                SubtensorModule::get_subnetwork_n(netuid) + 1
            ),
            Error::<Test>::MinAllowedUidsGreaterThanCurrentUids
        );
    });
}

#[test]
fn test_sudo_set_max_mechanism_count() {
    new_test_ext().execute_with(|| {
        // Normal case
        assert_ok!(AdminUtils::sudo_set_max_mechanism_count(
            <<Test as Config>::RuntimeOrigin>::root(),
            MechId::from(10)
        ));

        // Zero fails
        assert_noop!(
            AdminUtils::sudo_set_max_mechanism_count(
                <<Test as Config>::RuntimeOrigin>::root(),
                MechId::from(0)
            ),
            pallet_subtensor::Error::<Test>::InvalidValue
        );

        // Over max bound fails
        assert_noop!(
            AdminUtils::sudo_set_max_mechanism_count(
                <<Test as Config>::RuntimeOrigin>::root(),
                MechId::from(MAX_MECHANISM_COUNT_PER_SUBNET + 1)
            ),
            pallet_subtensor::Error::<Test>::InvalidValue
        );
    });
}

#[test]
fn test_sudo_set_min_non_immune_uids() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);

        let to_be_set: u16 = 12;
        let init_value: u16 = SubtensorModule::get_min_non_immune_uids(netuid);

        assert_ok!(AdminUtils::sudo_set_min_non_immune_uids(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            to_be_set
        ));

        assert!(init_value != to_be_set);
        assert_eq!(SubtensorModule::get_min_non_immune_uids(netuid), to_be_set);
    });
}

#[test]
fn test_sudo_set_start_call_delay_permissions_and_zero_delay() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let tempo: u16 = 13;
        let coldkey_account_id = U256::from(0);
        let non_root_account = U256::from(1);

        // Get initial delay value (should be non-zero)
        let initial_delay = pallet_subtensor::StartCallDelay::<Test>::get();
        assert_eq!(initial_delay, 0);

        // Test 1: Non-root account should fail to set delay
        assert_noop!(
            AdminUtils::sudo_set_start_call_delay(
                <<Test as Config>::RuntimeOrigin>::signed(non_root_account),
                0
            ),
            DispatchError::BadOrigin
        );

        // Test 2: Create a subnet
        add_network(netuid, tempo);

        if pallet_subtensor::FirstEmissionBlockNumber::<Test>::get(netuid).is_some() {
            pallet_subtensor::FirstEmissionBlockNumber::<Test>::remove(netuid);
        }

        assert_eq!(
            pallet_subtensor::FirstEmissionBlockNumber::<Test>::get(netuid),
            None,
            "Emission block should not be set yet"
        );
        assert_eq!(
            pallet_subtensor::SubnetOwner::<Test>::get(netuid),
            coldkey_account_id,
            "Default owner should be account 0"
        );

        // Test 3: Can successfully start the subnet immediately
        assert_ok!(pallet_subtensor::Pallet::<Test>::start_call(
            <<Test as Config>::RuntimeOrigin>::signed(coldkey_account_id),
            netuid
        ));

        // Verify emission has been set
        assert!(
            pallet_subtensor::FirstEmissionBlockNumber::<Test>::get(netuid).is_some(),
            "Emission should be set"
        );

        // Test 4: Root sets delay to zero
        assert_ok!(AdminUtils::sudo_set_start_call_delay(
            <<Test as Config>::RuntimeOrigin>::root(),
            0
        ));
        assert_eq!(
            pallet_subtensor::StartCallDelay::<Test>::get(),
            0,
            "Delay should now be zero"
        );

        // Verify event was emitted
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::SubtensorModule(
            pallet_subtensor::Event::StartCallDelaySet(0),
        ));

        // Test 5: Try to start the subnet again - should be FAILED (first emission block already set)
        assert_err!(
            pallet_subtensor::Pallet::<Test>::start_call(
                <<Test as Config>::RuntimeOrigin>::signed(coldkey_account_id),
                netuid
            ),
            pallet_subtensor::Error::<Test>::FirstEmissionBlockNumberAlreadySet
        );

        assert_eq!(
            pallet_subtensor::FirstEmissionBlockNumber::<Test>::get(netuid),
            Some(frame_system::Pallet::<Test>::block_number() + 1),
            "Emission should start at next block"
        );

        // Test 6: Try to start it a third time - should FAIL (already started)
        assert_err!(
            pallet_subtensor::Pallet::<Test>::start_call(
                <<Test as Config>::RuntimeOrigin>::signed(coldkey_account_id),
                netuid
            ),
            pallet_subtensor::Error::<Test>::FirstEmissionBlockNumberAlreadySet
        );
    });
}

#[test]
fn test_sudo_set_basket_concentration_cap() {
    new_test_ext().execute_with(|| {
        // Launch default: 1/16 of fund NAV per holding.
        assert_eq!(
            pallet_subtensor::BasketConcentrationCap::<Test>::get(),
            pallet_subtensor::DEFAULT_BASKET_CONCENTRATION_CAP
        );

        // Only root may set the cap.
        assert_noop!(
            AdminUtils::sudo_set_basket_concentration_cap(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                21846
            ),
            DispatchError::BadOrigin
        );

        // Zero would make every buy unsatisfiable once enforced.
        assert_noop!(
            AdminUtils::sudo_set_basket_concentration_cap(
                <<Test as Config>::RuntimeOrigin>::root(),
                0
            ),
            Error::<Test>::ValueNotInBounds
        );

        // Root sets a looser cap (~1/3) and the storage + event reflect it.
        assert_ok!(AdminUtils::sudo_set_basket_concentration_cap(
            <<Test as Config>::RuntimeOrigin>::root(),
            21846
        ));
        assert_eq!(
            pallet_subtensor::BasketConcentrationCap::<Test>::get(),
            21846
        );
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::BasketConcentrationCapSet { cap: 21846 },
        ));
    });
}

#[test]
fn test_sudo_set_basket_trading_enabled() {
    new_test_ext().execute_with(|| {
        // Launch default: trading is off.
        assert!(!pallet_subtensor::BasketTradingEnabled::<Test>::get());

        // Only root may flip the switch.
        assert_noop!(
            AdminUtils::sudo_set_basket_trading_enabled(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                true
            ),
            DispatchError::BadOrigin
        );
        assert!(!pallet_subtensor::BasketTradingEnabled::<Test>::get());

        assert_ok!(AdminUtils::sudo_set_basket_trading_enabled(
            <<Test as Config>::RuntimeOrigin>::root(),
            true
        ));
        assert!(pallet_subtensor::BasketTradingEnabled::<Test>::get());
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::BasketTradingToggled { enabled: true },
        ));

        assert_ok!(AdminUtils::sudo_set_basket_trading_enabled(
            <<Test as Config>::RuntimeOrigin>::root(),
            false
        ));
        assert!(!pallet_subtensor::BasketTradingEnabled::<Test>::get());
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::BasketTradingToggled { enabled: false },
        ));
    });
}

#[test]
fn test_sudo_set_basket_trading_frozen() {
    new_test_ext().execute_with(|| {
        let hotkey = U256::from(42);
        let other = U256::from(43);
        assert!(!pallet_subtensor::BasketTradingFrozen::<Test>::contains_key(hotkey));

        // Only root may freeze.
        assert_noop!(
            AdminUtils::sudo_set_basket_trading_frozen(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                hotkey,
                true
            ),
            DispatchError::BadOrigin
        );

        // Freeze one hotkey: only that hotkey is marked.
        assert_ok!(AdminUtils::sudo_set_basket_trading_frozen(
            <<Test as Config>::RuntimeOrigin>::root(),
            hotkey,
            true
        ));
        assert!(pallet_subtensor::BasketTradingFrozen::<Test>::contains_key(
            hotkey
        ));
        assert!(!pallet_subtensor::BasketTradingFrozen::<Test>::contains_key(other));
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::BasketTradingFrozenSet {
                hotkey,
                frozen: true,
            },
        ));

        // Freezing twice is idempotent; unfreezing removes the row and emits.
        assert_ok!(AdminUtils::sudo_set_basket_trading_frozen(
            <<Test as Config>::RuntimeOrigin>::root(),
            hotkey,
            true
        ));
        assert_ok!(AdminUtils::sudo_set_basket_trading_frozen(
            <<Test as Config>::RuntimeOrigin>::root(),
            hotkey,
            false
        ));
        assert!(!pallet_subtensor::BasketTradingFrozen::<Test>::contains_key(hotkey));
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::BasketTradingFrozenSet {
                hotkey,
                frozen: false,
            },
        ));
        // Unfreezing a never-frozen hotkey is a harmless no-op.
        assert_ok!(AdminUtils::sudo_set_basket_trading_frozen(
            <<Test as Config>::RuntimeOrigin>::root(),
            other,
            false
        ));
    });
}

#[test]
fn test_sudo_set_basket_daily_turnover_cap() {
    new_test_ext().execute_with(|| {
        // Launch default: 10% of fund NAV per window.
        assert_eq!(
            pallet_subtensor::BasketDailyTurnoverCap::<Test>::get(),
            pallet_subtensor::DEFAULT_BASKET_DAILY_TURNOVER_CAP
        );

        // Only root may set the cap.
        assert_noop!(
            AdminUtils::sudo_set_basket_daily_turnover_cap(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                1000
            ),
            DispatchError::BadOrigin
        );

        // Zero would refuse every trade; rejected.
        assert_noop!(
            AdminUtils::sudo_set_basket_daily_turnover_cap(
                <<Test as Config>::RuntimeOrigin>::root(),
                0
            ),
            Error::<Test>::ValueNotInBounds
        );
        assert_eq!(
            pallet_subtensor::BasketDailyTurnoverCap::<Test>::get(),
            pallet_subtensor::DEFAULT_BASKET_DAILY_TURNOVER_CAP
        );

        // Root sets a new cap (100%) and the storage + event reflect it.
        assert_ok!(AdminUtils::sudo_set_basket_daily_turnover_cap(
            <<Test as Config>::RuntimeOrigin>::root(),
            u16::MAX
        ));
        assert_eq!(
            pallet_subtensor::BasketDailyTurnoverCap::<Test>::get(),
            u16::MAX
        );
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::BasketDailyTurnoverCapSet { cap: u16::MAX },
        ));
    });
}

#[test]
fn test_sudo_set_basket_claim_dust() {
    new_test_ext().execute_with(|| {
        assert_eq!(
            pallet_subtensor::BasketClaimRowDustCapTao::<Test>::get(),
            pallet_subtensor::DEFAULT_BASKET_CLAIM_ROW_DUST_CAP_TAO
        );
        assert_eq!(
            pallet_subtensor::BasketClaimRowDustBps::<Test>::get(),
            pallet_subtensor::DEFAULT_BASKET_CLAIM_ROW_DUST_BPS
        );
        assert_eq!(
            pallet_subtensor::BasketClaimSliceDustTao::<Test>::get(),
            pallet_subtensor::DEFAULT_BASKET_CLAIM_SLICE_DUST_TAO
        );
        assert_eq!(
            pallet_subtensor::BasketClaimForfeitCapTao::<Test>::get(),
            pallet_subtensor::DEFAULT_BASKET_CLAIM_FORFEIT_CAP_TAO
        );
        assert_eq!(
            pallet_subtensor::DEFAULT_BASKET_CLAIM_ROW_DUST_CAP_TAO,
            1_000_000_000
        );
        assert_eq!(pallet_subtensor::DEFAULT_BASKET_CLAIM_ROW_DUST_BPS, 10);
        assert_eq!(
            pallet_subtensor::DEFAULT_BASKET_CLAIM_SLICE_DUST_TAO,
            100_000
        );
        assert_eq!(
            pallet_subtensor::DEFAULT_BASKET_CLAIM_FORFEIT_CAP_TAO,
            10_000_000
        );

        assert_noop!(
            AdminUtils::sudo_set_basket_claim_dust(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                5_000_000_000,
                20,
                1_000_000,
                20_000_000
            ),
            DispatchError::BadOrigin
        );
        assert_noop!(
            AdminUtils::sudo_set_basket_claim_dust(
                <<Test as Config>::RuntimeOrigin>::root(),
                5_000_000_000,
                10_001,
                1_000_000,
                20_000_000
            ),
            Error::<Test>::ValueNotInBounds
        );

        assert_ok!(AdminUtils::sudo_set_basket_claim_dust(
            <<Test as Config>::RuntimeOrigin>::root(),
            5_000_000_000,
            20,
            1_000_000,
            20_000_000
        ));
        assert_eq!(
            pallet_subtensor::BasketClaimRowDustCapTao::<Test>::get(),
            5_000_000_000
        );
        assert_eq!(pallet_subtensor::BasketClaimRowDustBps::<Test>::get(), 20);
        assert_eq!(
            pallet_subtensor::BasketClaimSliceDustTao::<Test>::get(),
            1_000_000
        );
        assert_eq!(
            pallet_subtensor::BasketClaimForfeitCapTao::<Test>::get(),
            20_000_000
        );
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::BasketClaimDustSet {
                row_cap_rao: 5_000_000_000,
                row_bps: 20,
                slice_rao: 1_000_000,
                forfeit_cap_rao: 20_000_000,
            },
        ));

        // Zeros are allowed: they turn the skips off (every priced row is redeemed).
        assert_ok!(AdminUtils::sudo_set_basket_claim_dust(
            <<Test as Config>::RuntimeOrigin>::root(),
            0,
            0,
            0,
            0
        ));
        assert_eq!(pallet_subtensor::BasketClaimRowDustCapTao::<Test>::get(), 0);
        assert_eq!(pallet_subtensor::BasketClaimRowDustBps::<Test>::get(), 0);
        assert_eq!(pallet_subtensor::BasketClaimSliceDustTao::<Test>::get(), 0);
        assert_eq!(pallet_subtensor::BasketClaimForfeitCapTao::<Test>::get(), 0);
    });
}

#[test]
fn null_consensus_rejects_root_subnet() {
    new_test_ext().execute_with(|| {
        add_network(NetUid::ROOT, 10);
        SubtensorModule::set_admin_freeze_window(0);
        assert_noop!(
            AdminUtils::sudo_set_epoch_consensus(
                RuntimeOrigin::root(),
                NetUid::ROOT,
                EpochConsensus::Null
            ),
            pallet_subtensor::Error::<Test>::InvalidValue
        );
        assert_eq!(
            SubtensorModule::get_epoch_consensus(NetUid::ROOT),
            EpochConsensus::Yuma
        );
    });
}

#[test]
fn null_consensus_capacity_and_switch_boundaries() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);
        SubtensorModule::set_admin_freeze_window(0);
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            RuntimeOrigin::root(),
            netuid,
            EpochConsensus::Null
        ));
        assert_ok!(AdminUtils::sudo_set_max_allowed_uids(
            RuntimeOrigin::root(),
            netuid,
            2_500
        ));
        assert_noop!(
            AdminUtils::sudo_set_max_allowed_uids(RuntimeOrigin::root(), netuid, 2_501),
            Error::<Test>::MaxAllowedUidsGreaterThanDefaultMaxAllowedUids
        );
        assert_ok!(SubtensorModule::do_set_mechanism_count(
            netuid,
            MechId::from(2)
        ));
        assert_ok!(AdminUtils::sudo_set_max_allowed_uids(
            RuntimeOrigin::root(),
            netuid,
            2_500
        ));
        pallet_subtensor::SubnetworkN::<Test>::insert(netuid, 129);
        assert_noop!(
            AdminUtils::sudo_set_epoch_consensus(
                RuntimeOrigin::root(),
                netuid,
                EpochConsensus::Yuma
            ),
            pallet_subtensor::Error::<Test>::TooManyUIDsPerMechanism
        );
        assert_eq!(SubtensorModule::get_max_allowed_uids(netuid), 2_500);
        assert_eq!(
            SubtensorModule::get_epoch_consensus(netuid),
            EpochConsensus::Null
        );
        pallet_subtensor::SubnetworkN::<Test>::insert(netuid, 128);
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            RuntimeOrigin::root(),
            netuid,
            EpochConsensus::Yuma
        ));
        assert_eq!(SubtensorModule::get_max_allowed_uids(netuid), 128);
        assert_noop!(
            AdminUtils::sudo_set_max_allowed_uids(RuntimeOrigin::root(), netuid, 129),
            pallet_subtensor::Error::<Test>::TooManyUIDsPerMechanism
        );
    });
}

#[test]
fn null_root_allows_sixteen_mechanisms_without_uid_scaling() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);
        SubtensorModule::set_admin_freeze_window(0);
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            RuntimeOrigin::root(),
            netuid,
            EpochConsensus::Null
        ));
        assert_ok!(AdminUtils::sudo_set_max_allowed_uids(
            RuntimeOrigin::root(),
            netuid,
            256
        ));
        assert_ok!(AdminUtils::sudo_set_max_mechanism_count(
            RuntimeOrigin::root(),
            MechId::from(16)
        ));
        assert_ok!(AdminUtils::sudo_set_mechanism_count(
            RuntimeOrigin::root(),
            netuid,
            MechId::from(16)
        ));
        assert_eq!(
            SubtensorModule::get_current_mechanism_count(netuid),
            MechId::from(16)
        );
        assert_eq!(SubtensorModule::get_max_allowed_uids(netuid), 256);
        assert_ok!(AdminUtils::sudo_set_max_allowed_uids(
            RuntimeOrigin::root(),
            netuid,
            2_500
        ));
        assert_eq!(SubtensorModule::get_max_allowed_uids(netuid), 2_500);
    });
}

#[test]
fn null_consensus_owner_switch_trim_and_emission_vector() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let owner = U256::from(9_999);
        add_network(netuid, u16::MAX - 1);
        SubnetOwner::<Test>::insert(netuid, owner);
        SubtensorModule::set_admin_freeze_window(0);
        pallet_subtensor::OwnerHyperparamRateLimit::<Test>::put(0);
        SubtensorModule::set_immunity_period(netuid, 0);
        SubtensorModule::set_weights_set_rate_limit(netuid, 0);
        SubtensorModule::set_commit_reveal_weights_enabled(netuid, false);
        let origin = || RuntimeOrigin::signed(owner);
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            origin(),
            netuid,
            EpochConsensus::Null
        ));
        assert_ok!(AdminUtils::sudo_set_max_allowed_uids(origin(), netuid, 300));
        for uid in 0..300u16 {
            SubtensorModule::append_neuron(netuid, &U256::from(uid), 0);
        }
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &U256::from(0),
            &U256::from(0),
            netuid,
            1_000_000_000u64.into(),
        );
        SubtensorModule::set_max_allowed_validators(netuid, 1);
        SubtensorModule::set_validator_permit_for_uid(netuid, 0, true);
        System::set_block_number(1);
        assert_ok!(SubtensorModule::set_weights(
            RuntimeOrigin::signed(U256::from(0)),
            netuid,
            vec![2, 3],
            vec![3, 1],
            0
        ));
        let null_output = SubtensorModule::epoch(netuid, 1_000_001u64.into());
        assert_eq!(null_output.len(), 300);
        let total: u128 = null_output
            .iter()
            .map(|(_, miner, validator)| {
                u128::from(u64::from(*miner)) + u128::from(u64::from(*validator))
            })
            .sum();
        assert_eq!(total, 1_000_001);
        assert_noop!(
            AdminUtils::sudo_set_epoch_consensus(origin(), netuid, EpochConsensus::Yuma),
            pallet_subtensor::Error::<Test>::TooManyUIDsPerMechanism
        );
        assert_ok!(AdminUtils::sudo_trim_to_max_allowed_uids(
            origin(),
            netuid,
            256
        ));
        assert_eq!(SubtensorModule::get_subnetwork_n(netuid), 256);
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            origin(),
            netuid,
            EpochConsensus::Yuma
        ));
        assert_eq!(SubtensorModule::get_max_allowed_uids(netuid), 256);
        let yuma_output = SubtensorModule::epoch(netuid, 1_000_001u64.into());
        assert_eq!(yuma_output.len(), 256);
        assert!(
            yuma_output
                .iter()
                .map(|(_, miner, validator)| u128::from(u64::from(*miner))
                    + u128::from(u64::from(*validator)))
                .sum::<u128>()
                <= 1_000_001
        );
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            origin(),
            netuid,
            EpochConsensus::Null
        ));
        assert_eq!(
            SubtensorModule::epoch(netuid, 1_000_001u64.into()).len(),
            256
        );
    });
}

#[test]
fn null_pruning_continuation_preserves_owner_auth_and_original_cooldown() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let owner = U256::from(9_999);
        add_network(netuid, u16::MAX - 1);
        SubnetOwner::<Test>::insert(netuid, owner);
        SubtensorModule::set_admin_freeze_window(0);
        SubtensorModule::set_immunity_period(netuid, 0);
        SubtensorModule::set_max_allowed_uids(netuid, 192);
        for uid in 0..192u16 {
            SubtensorModule::append_neuron(netuid, &U256::from(uid), 0);
        }
        SubtensorModule::set_max_allowed_validators(netuid, 123);
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            RuntimeOrigin::root(),
            netuid,
            EpochConsensus::Null,
        ));
        assert_eq!(
            SavedYumaMaxAllowedValidators::<Test>::get(netuid),
            Some(123)
        );
        System::set_block_number(100);
        assert_ok!(AdminUtils::sudo_trim_null_uids_batch(
            RuntimeOrigin::signed(owner),
            netuid,
            64,
        ));
        assert_eq!(SubnetworkN::<Test>::get(netuid), 128);
        assert_eq!(NullPruningTarget::<Test>::get(netuid), Some(64));
        assert!(
            AdminUtils::sudo_trim_null_uids_batch(
                RuntimeOrigin::signed(U256::from(55_555)),
                netuid,
                64,
            )
            .is_err()
        );
        assert_noop!(
            AdminUtils::sudo_trim_null_uids_batch(RuntimeOrigin::signed(owner), netuid, 65,),
            SubtensorError::<Test>::TxRateLimitExceeded
        );
        assert_eq!(SubnetworkN::<Test>::get(netuid), 128);
        assert_ok!(AdminUtils::sudo_trim_null_uids_batch(
            RuntimeOrigin::signed(owner),
            netuid,
            64,
        ));
        assert_eq!(SubnetworkN::<Test>::get(netuid), 64);
        assert_eq!(NullPruningTarget::<Test>::get(netuid), None);
        assert_noop!(
            AdminUtils::sudo_trim_null_uids_batch(RuntimeOrigin::signed(owner), netuid, 64,),
            SubtensorError::<Test>::TxRateLimitExceeded
        );
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            RuntimeOrigin::root(),
            netuid,
            EpochConsensus::Yuma,
        ));
        assert_eq!(SavedYumaMaxAllowedValidators::<Test>::get(netuid), None);
        assert_eq!(SubtensorModule::get_max_allowed_validators(netuid), 64);
    });
}

#[test]
fn null_repeated_mode_setting_preserves_saved_yuma_validator_limit() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, u16::MAX - 1);
        SubtensorModule::set_admin_freeze_window(0);
        SubtensorModule::set_max_allowed_validators(netuid, 123);
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            RuntimeOrigin::root(),
            netuid,
            EpochConsensus::Null
        ));
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            RuntimeOrigin::root(),
            netuid,
            EpochConsensus::Null
        ));
        assert_eq!(
            SavedYumaMaxAllowedValidators::<Test>::get(netuid),
            Some(123)
        );
        assert_ok!(AdminUtils::sudo_set_epoch_consensus(
            RuntimeOrigin::root(),
            netuid,
            EpochConsensus::Yuma
        ));
        assert_eq!(SubtensorModule::get_max_allowed_validators(netuid), 123);
        assert_eq!(SavedYumaMaxAllowedValidators::<Test>::get(netuid), None);
    });
}

#[test]
fn pow_toggle_obeys_owner_cooldown_freeze_and_root_exclusion() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);
        let owner = U256::from(9);
        SubnetOwner::<Test>::insert(netuid, owner);
        pallet_subtensor::OwnerHyperparamRateLimit::<Test>::put(5);
        assert_ok!(AdminUtils::sudo_set_network_pow_registration_allowed(
            RuntimeOrigin::signed(owner),
            netuid,
            true
        ));
        assert!(
            AdminUtils::sudo_set_network_pow_registration_allowed(
                RuntimeOrigin::signed(owner),
                netuid,
                false
            )
            .is_err()
        );
        assert!(SubtensorModule::get_network_pow_registration_allowed(
            netuid
        ));
        pallet_subtensor::LastEpochBlock::<Test>::insert(netuid, 0);
        assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
            RuntimeOrigin::root(),
            3
        ));
        run_to_block(8);
        assert_noop!(
            AdminUtils::sudo_set_network_pow_registration_allowed(
                RuntimeOrigin::root(),
                netuid,
                false
            ),
            SubtensorError::<Test>::AdminActionProhibitedDuringWeightsWindow
        );
        assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
            RuntimeOrigin::root(),
            0
        ));
        add_network(NetUid::ROOT, 10);
        assert_err!(
            AdminUtils::sudo_set_network_pow_registration_allowed(
                RuntimeOrigin::root(),
                NetUid::ROOT,
                true
            ),
            Error::<Test>::NotPermittedOnRootSubnet
        );
    });
}

#[test]
fn owner_registration_routes_are_independent_and_cannot_both_be_disabled() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);
        let owner = U256::from(9);
        SubnetOwner::<Test>::insert(netuid, owner);
        pallet_subtensor::OwnerHyperparamRateLimit::<Test>::put(0);
        SubtensorModule::set_admin_freeze_window(0);
        assert_noop!(
            AdminUtils::sudo_set_network_registration_allowed(
                RuntimeOrigin::signed(U256::from(10)),
                netuid,
                false
            ),
            DispatchError::BadOrigin
        );
        assert_noop!(
            AdminUtils::sudo_set_network_registration_allowed(
                RuntimeOrigin::signed(owner),
                netuid,
                false
            ),
            Error::<Test>::InvalidValue
        );
        assert!(SubtensorModule::get_network_registration_allowed(netuid));
        assert_ok!(AdminUtils::sudo_set_network_pow_registration_allowed(
            RuntimeOrigin::signed(owner),
            netuid,
            true
        ));
        assert_ok!(AdminUtils::sudo_set_network_registration_allowed(
            RuntimeOrigin::signed(owner),
            netuid,
            false
        ));
        assert!(!SubtensorModule::get_network_registration_allowed(netuid));
        assert_noop!(
            AdminUtils::sudo_set_network_pow_registration_allowed(
                RuntimeOrigin::signed(owner),
                netuid,
                false
            ),
            Error::<Test>::InvalidValue
        );
        assert!(SubtensorModule::get_network_pow_registration_allowed(
            netuid
        ));
        assert_ok!(AdminUtils::sudo_set_network_registration_allowed(
            RuntimeOrigin::signed(owner),
            netuid,
            true
        ));
        assert_ok!(AdminUtils::sudo_set_network_pow_registration_allowed(
            RuntimeOrigin::signed(owner),
            netuid,
            false
        ));
        assert_noop!(
            AdminUtils::sudo_set_network_registration_allowed(RuntimeOrigin::root(), netuid, false),
            Error::<Test>::InvalidValue
        );
        assert_noop!(
            AdminUtils::sudo_set_network_registration_allowed(
                RuntimeOrigin::signed(owner),
                NetUid::ROOT,
                false
            ),
            DispatchError::BadOrigin
        );
        assert_ok!(AdminUtils::sudo_set_network_registration_allowed(
            RuntimeOrigin::root(),
            NetUid::ROOT,
            false
        ));
    });
}

#[test]
fn burn_toggle_obeys_owner_cooldown_and_freeze() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);
        let owner = U256::from(9);
        SubnetOwner::<Test>::insert(netuid, owner);
        pallet_subtensor::OwnerHyperparamRateLimit::<Test>::put(5);
        SubtensorModule::set_admin_freeze_window(0);
        SubtensorModule::set_network_pow_registration_allowed(netuid, true);
        assert_ok!(AdminUtils::sudo_set_network_registration_allowed(
            RuntimeOrigin::signed(owner),
            netuid,
            false
        ));
        assert!(
            AdminUtils::sudo_set_network_registration_allowed(
                RuntimeOrigin::signed(owner),
                netuid,
                true
            )
            .is_err()
        );
        assert!(!SubtensorModule::get_network_registration_allowed(netuid));
        pallet_subtensor::LastEpochBlock::<Test>::insert(netuid, 0);
        SubtensorModule::set_admin_freeze_window(3);
        run_to_block(8);
        assert_noop!(
            AdminUtils::sudo_set_network_registration_allowed(RuntimeOrigin::root(), netuid, true),
            SubtensorError::<Test>::AdminActionProhibitedDuringWeightsWindow
        );
    });
}

#[test]
fn test_sudo_set_basket_trade_max_slippage_bps() {
    new_test_ext().execute_with(|| {
        assert_eq!(
            BasketTradeMaxSlippageBps::<Test>::get(),
            DEFAULT_BASKET_TRADE_MAX_SLIPPAGE_BPS
        );
        assert_eq!(DEFAULT_BASKET_TRADE_MAX_SLIPPAGE_BPS, 200);

        assert_noop!(
            AdminUtils::sudo_set_basket_trade_max_slippage_bps(
                RuntimeOrigin::signed(U256::from(1)),
                500
            ),
            DispatchError::BadOrigin
        );
        for bps in [0, 10_001] {
            assert_noop!(
                AdminUtils::sudo_set_basket_trade_max_slippage_bps(RuntimeOrigin::root(), bps),
                Error::<Test>::ValueNotInBounds
            );
        }
        assert_eq!(BasketTradeMaxSlippageBps::<Test>::get(), 200);

        assert_ok!(AdminUtils::sudo_set_basket_trade_max_slippage_bps(
            RuntimeOrigin::root(),
            500
        ));
        assert_eq!(BasketTradeMaxSlippageBps::<Test>::get(), 500);
        System::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::BasketTradeMaxSlippageBpsSet { bps: 500 },
        ));
    });
}

#[test]
fn test_sudo_set_basket_trade_refill_blocks() {
    new_test_ext().execute_with(|| {
        assert_eq!(
            BasketTradeRefillBlocks::<Test>::get(),
            DEFAULT_BASKET_TRADE_REFILL_BLOCKS
        );
        assert_eq!(DEFAULT_BASKET_TRADE_REFILL_BLOCKS, 7200);

        assert_noop!(
            AdminUtils::sudo_set_basket_trade_refill_blocks(
                RuntimeOrigin::signed(U256::from(1)),
                14_400
            ),
            DispatchError::BadOrigin
        );
        assert_noop!(
            AdminUtils::sudo_set_basket_trade_refill_blocks(RuntimeOrigin::root(), 0),
            Error::<Test>::ValueNotInBounds
        );
        assert_eq!(BasketTradeRefillBlocks::<Test>::get(), 7200);

        assert_ok!(AdminUtils::sudo_set_basket_trade_refill_blocks(
            RuntimeOrigin::root(),
            14_400
        ));
        assert_eq!(BasketTradeRefillBlocks::<Test>::get(), 14_400);
        System::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::BasketTradeRefillBlocksSet { blocks: 14_400 },
        ));
    });
}

#[test]
fn test_sudo_set_basket_trade_price_reference() {
    new_test_ext().execute_with(|| {
        assert_eq!(
            BasketTradePriceReferenceMode::<Test>::get(),
            BasketTradePriceReference::StrictestEmaAndSpot
        );
        assert_noop!(
            AdminUtils::sudo_set_basket_trade_price_reference(
                RuntimeOrigin::signed(U256::from(1)),
                BasketTradePriceReference::SpotOnly
            ),
            DispatchError::BadOrigin
        );

        assert_ok!(AdminUtils::sudo_set_basket_trade_price_reference(
            RuntimeOrigin::root(),
            BasketTradePriceReference::SpotOnly
        ));
        assert_eq!(
            BasketTradePriceReferenceMode::<Test>::get(),
            BasketTradePriceReference::SpotOnly
        );
        System::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::BasketTradePriceReferenceSet {
                reference: BasketTradePriceReference::SpotOnly,
            },
        ));
    });
}

#[test]
fn test_sudo_set_basket_min_trade_tao() {
    new_test_ext().execute_with(|| {
        assert_eq!(BasketMinTradeTao::<Test>::get(), 500_000_000);
        assert_noop!(
            AdminUtils::sudo_set_basket_min_trade_tao(RuntimeOrigin::signed(U256::from(1)), 0),
            DispatchError::BadOrigin
        );
        for min_trade_rao in [100_000_000, 1_000_000_000, 0, u64::MAX] {
            assert_ok!(AdminUtils::sudo_set_basket_min_trade_tao(
                RuntimeOrigin::root(),
                min_trade_rao
            ));
            assert_eq!(BasketMinTradeTao::<Test>::get(), min_trade_rao);
            System::assert_last_event(RuntimeEvent::AdminUtils(
                crate::Event::BasketMinTradeTaoSet { min_trade_rao },
            ));
        }
    });
}

// =============================================================================
// Emission weight vector (etao)
// =============================================================================

#[test]
fn test_sudo_set_subnet_emission_weights_rate_limit() {
    new_test_ext().execute_with(|| {
        assert!(!SubnetEmissionWeightsRateLimit::<Test>::exists());
        assert_eq!(
            SubnetEmissionWeightsRateLimit::<Test>::get(),
            DefaultSubnetEmissionWeightsRateLimit::<Test>::get()
        );
        SubnetEmissionWeightsRateLimit::<Test>::put(if cfg!(feature = "fast-runtime") {
            1
        } else {
            360
        });
        let netuid = NetUid::from(1);
        let owner = U256::from(1324);
        emission_weights_call_setup(netuid, owner);
        let (uids, values) =
            emission_weights_full(emission_fraction(10, 100), emission_fraction(40, 100));

        assert_noop!(
            AdminUtils::sudo_set_subnet_emission_weights_rate_limit(
                RuntimeOrigin::signed(owner),
                360
            ),
            DispatchError::BadOrigin
        );
        assert_ok!(AdminUtils::sudo_set_subnet_emission_weights(
            RuntimeOrigin::signed(owner),
            netuid,
            uids,
            values
        ));
        assert_ok!(AdminUtils::sudo_set_subnet_emission_weights_rate_limit(
            RuntimeOrigin::root(),
            360
        ));
        assert_eq!(SubnetEmissionWeightsRateLimit::<Test>::get(), 360);
        System::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::SubnetEmissionWeightsRateLimitSet { rate_limit: 360 },
        ));

        let last_block = SubtensorModule::get_current_block_as_u64().max(361);
        System::set_block_number(last_block);
        let limit_tx = TransactionType::from(Hyperparameter::EmissionWeights);
        limit_tx.set_last_block_on_subnet::<Test>(&owner, netuid, last_block.saturating_sub(359));
        assert!(!limit_tx.passes_rate_limit_on_subnet::<Test>(&owner, netuid));
        limit_tx.set_last_block_on_subnet::<Test>(&owner, netuid, last_block.saturating_sub(360));
        assert!(limit_tx.passes_rate_limit_on_subnet::<Test>(&owner, netuid));
    });
}

fn emission_weights_call_setup(netuid: NetUid, owner: U256) {
    add_network(netuid, 10);
    SubnetOwner::<Test>::insert(netuid, owner);
    assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
        <<Test as Config>::RuntimeOrigin>::root(),
        0
    ));
}

/// `[0, 0, owner, validator, rest]` as the sparse `(uids, values)` pair.
fn emission_weights_full(owner: u64, validator: u64) -> (Vec<u16>, Vec<u64>) {
    let miner = EMISSION_WEIGHT_ONE
        .saturating_sub(owner)
        .saturating_sub(validator);
    (vec![0, 1, 2, 3, 4], vec![0, 0, owner, validator, miner])
}

#[test]
fn test_sudo_set_subnet_emission_weights_owner_and_rate_limit() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let owner = U256::from(1324);
        let stranger = U256::from(99);
        emission_weights_call_setup(netuid, owner);

        let (uids, values) =
            emission_weights_full(emission_fraction(10, 100), emission_fraction(40, 100));

        // Only the owner or root may call.
        assert_noop!(
            AdminUtils::sudo_set_subnet_emission_weights(
                <<Test as Config>::RuntimeOrigin>::signed(stranger),
                netuid,
                uids.clone(),
                values.clone()
            ),
            DispatchError::BadOrigin
        );

        // First owner call is never rate limited.
        assert_ok!(AdminUtils::sudo_set_subnet_emission_weights(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            uids.clone(),
            values.clone()
        ));
        assert_eq!(
            SubtensorModule::get_subnet_emission_weights(netuid).to_vec(),
            values
        );
        let limit_tx = TransactionType::from(Hyperparameter::EmissionWeights);
        assert_eq!(
            limit_tx.rate_limit_on_subnet::<Test>(netuid),
            SubnetEmissionWeightsRateLimit::<Test>::get()
        );

        // An immediate second owner call is blocked by the configured limit...
        let (uids2, values2) = emission_weights_full(0, emission_fraction(45, 100));
        assert_noop!(
            AdminUtils::sudo_set_subnet_emission_weights(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                uids2.clone(),
                values2.clone()
            ),
            SubtensorError::<Test>::TxRateLimitExceeded
        );
        // ...root is not.
        assert_ok!(AdminUtils::sudo_set_subnet_emission_weights(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            uids2.clone(),
            values2.clone()
        ));
        assert_eq!(
            SubtensorModule::get_subnet_emission_weights(netuid).to_vec(),
            values2
        );

        // The limit is keyed per subnet, not per owner coldkey: a new owner is still
        // bound by the previous owner's call.
        let new_owner = U256::from(1325);
        SubnetOwner::<Test>::insert(netuid, new_owner);
        assert_noop!(
            AdminUtils::sudo_set_subnet_emission_weights(
                <<Test as Config>::RuntimeOrigin>::signed(new_owner),
                netuid,
                uids.clone(),
                values.clone()
            ),
            SubtensorError::<Test>::TxRateLimitExceeded
        );

        // Once the window has passed the owner may call again.
        let limit = SubnetEmissionWeightsRateLimit::<Test>::get();
        limit_tx.set_last_block_on_subnet::<Test>(
            &new_owner,
            netuid,
            SubtensorModule::get_current_block_as_u64().saturating_sub(limit),
        );
        assert_ok!(AdminUtils::sudo_set_subnet_emission_weights(
            <<Test as Config>::RuntimeOrigin>::signed(new_owner),
            netuid,
            uids,
            values.clone()
        ));
        assert_eq!(
            SubtensorModule::get_subnet_emission_weights(netuid).to_vec(),
            values
        );

        // Dissolution clears the per-subnet key, so a reused netuid starts fresh.
        assert!(limit_tx.last_block_on_subnet::<Test>(&new_owner, netuid) > 0);
        let mut meter = frame_support::weights::WeightMeter::new();
        assert!(SubtensorModule::remove_network_parameters(
            netuid, &mut meter
        ));
        assert_eq!(limit_tx.last_block_on_subnet::<Test>(&new_owner, netuid), 0);
    });
}

#[test]
fn test_sudo_set_subnet_emission_weights_root_obeys_rules() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        emission_weights_call_setup(netuid, U256::from(1));
        let (uids, values) = emission_weights_full(
            MAX_OWNER_EMISSION.saturating_add(1),
            emission_fraction(34, 100),
        );
        assert_noop!(
            AdminUtils::sudo_set_subnet_emission_weights(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                uids,
                values
            ),
            SubtensorError::<Test>::OwnerEmissionAboveMaximum
        );
        assert_noop!(
            AdminUtils::sudo_set_subnet_emission_weights(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                vec![3],
                vec![emission_fraction(40, 100)]
            ),
            SubtensorError::<Test>::EmissionWeightsDoNotSumToOne
        );
        assert_noop!(
            AdminUtils::sudo_set_subnet_emission_weights(
                <<Test as Config>::RuntimeOrigin>::root(),
                NetUid::from(7),
                vec![3],
                vec![emission_fraction(40, 100)]
            ),
            SubtensorError::<Test>::SubnetNotExists
        );
    });
}

#[test]
fn test_sudo_set_subnet_emission_weights_respects_freeze_window() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let owner = U256::from(9);
        let tempo: u16 = 10;
        add_network(netuid, tempo);
        SubnetOwner::<Test>::insert(netuid, owner);
        assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
            <<Test as Config>::RuntimeOrigin>::root(),
            3
        ));
        pallet_subtensor::LastEpochBlock::<Test>::insert(netuid, 0);
        run_to_block(tempo as u64 - 2);

        let (uids, values) = emission_weights_full(0, emission_fraction(45, 100));
        assert_noop!(
            AdminUtils::sudo_set_subnet_emission_weights(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                uids.clone(),
                values.clone()
            ),
            SubtensorError::<Test>::AdminActionProhibitedDuringWeightsWindow
        );
        assert_noop!(
            AdminUtils::sudo_set_subnet_emission_weights(
                <<Test as Config>::RuntimeOrigin>::root(),
                netuid,
                uids,
                values
            ),
            SubtensorError::<Test>::AdminActionProhibitedDuringWeightsWindow
        );
    });
}

#[test]
fn test_sudo_set_tao_usd_price_oracle() {
    new_test_ext().execute_with(|| {
        let oracle = U256::from(9);
        pallet_subtensor::TaoUsdPrice::<Test>::put(pallet_subtensor::TaoUsdPriceState {
            accepted: 1,
            feed: 1,
            fed_at: 0,
        });
        assert_noop!(
            AdminUtils::sudo_set_tao_usd_price_oracle(
                <<Test as Config>::RuntimeOrigin>::signed(oracle),
                Some(oracle)
            ),
            DispatchError::BadOrigin
        );

        assert_ok!(AdminUtils::sudo_set_tao_usd_price_oracle(
            <<Test as Config>::RuntimeOrigin>::root(),
            Some(oracle)
        ));
        assert_eq!(
            pallet_subtensor::TaoUsdPriceOracle::<Test>::get(),
            Some(oracle)
        );
        assert_eq!(pallet_subtensor::TaoUsdPrice::<Test>::get(), None);
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::TaoUsdPriceOracleSet {
                oracle: Some(oracle),
            },
        ));

        assert_ok!(AdminUtils::sudo_set_tao_usd_price_oracle(
            <<Test as Config>::RuntimeOrigin>::root(),
            None
        ));
        assert_eq!(pallet_subtensor::TaoUsdPriceOracle::<Test>::get(), None);
    });
}

#[test]
fn test_sudo_set_subnet_gamma_enabled() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let owner = U256::from(5);
        add_network(netuid, 10);
        SubnetOwner::<Test>::insert(netuid, owner);
        SubtensorModule::set_tempo_unchecked(netuid, 1);
        assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
            <<Test as Config>::RuntimeOrigin>::root(),
            0
        ));

        assert_noop!(
            AdminUtils::sudo_set_subnet_gamma_enabled(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(6)),
                netuid,
                true
            ),
            DispatchError::BadOrigin
        );
        assert_ok!(AdminUtils::sudo_set_subnet_gamma_enabled(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            true
        ));
        assert!(pallet_subtensor::SubnetGammaEnabled::<Test>::get(netuid));
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::SubnetGammaEnabledSet {
                netuid,
                enabled: true,
            },
        ));

        // The owner is rate limited; root is not.
        assert_noop!(
            AdminUtils::sudo_set_subnet_gamma_enabled(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                false
            ),
            SubtensorError::<Test>::TxRateLimitExceeded
        );
        assert_ok!(AdminUtils::sudo_set_subnet_gamma_enabled(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            false
        ));
        assert!(!pallet_subtensor::SubnetGammaEnabled::<Test>::get(netuid));

        // The root subnet and missing subnets are refused, even for root.
        add_network(NetUid::ROOT, 10);
        assert_noop!(
            AdminUtils::sudo_set_subnet_gamma_enabled(
                <<Test as Config>::RuntimeOrigin>::root(),
                NetUid::ROOT,
                true
            ),
            Error::<Test>::NotPermittedOnRootSubnet
        );
        assert_noop!(
            AdminUtils::sudo_set_subnet_gamma_enabled(
                <<Test as Config>::RuntimeOrigin>::root(),
                NetUid::from(99),
                true
            ),
            Error::<Test>::SubnetDoesNotExist
        );

        // Both are refused inside the admin freeze window.
        let windowed = NetUid::from(2);
        add_network(windowed, 10);
        SubnetOwner::<Test>::insert(windowed, owner);
        assert_ok!(AdminUtils::sudo_set_admin_freeze_window(
            <<Test as Config>::RuntimeOrigin>::root(),
            3
        ));
        pallet_subtensor::LastEpochBlock::<Test>::insert(windowed, 0);
        run_to_block(8);
        assert_noop!(
            AdminUtils::sudo_set_subnet_gamma_enabled(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                windowed,
                true
            ),
            SubtensorError::<Test>::AdminActionProhibitedDuringWeightsWindow
        );
        assert_noop!(
            AdminUtils::sudo_set_subnet_gamma_enabled(
                <<Test as Config>::RuntimeOrigin>::root(),
                windowed,
                true
            ),
            SubtensorError::<Test>::AdminActionProhibitedDuringWeightsWindow
        );
    });
}

#[test]
fn test_sudo_set_gamma_enabled() {
    new_test_ext().execute_with(|| {
        assert!(!pallet_subtensor::GammaEnabled::<Test>::get());
        assert_noop!(
            AdminUtils::sudo_set_gamma_enabled(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                true
            ),
            DispatchError::BadOrigin
        );

        assert_ok!(AdminUtils::sudo_set_gamma_enabled(
            <<Test as Config>::RuntimeOrigin>::root(),
            true
        ));
        assert!(pallet_subtensor::GammaEnabled::<Test>::get());
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::GammaEnabledSet { enabled: true },
        ));

        assert_ok!(AdminUtils::sudo_set_gamma_enabled(
            <<Test as Config>::RuntimeOrigin>::root(),
            false
        ));
        assert!(!pallet_subtensor::GammaEnabled::<Test>::get());
    });
}

#[test]
fn test_sudo_set_subnet_emission_weights_v2() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        let owner = U256::from(1324);
        emission_weights_call_setup(netuid, owner);
        let target = NetUid::from(2);
        add_network(target, 10);
        pallet_subtensor::SubnetGammaEnabled::<Test>::insert(target, true);
        assert_ok!(AdminUtils::sudo_set_subnet_gamma_emission_whitelisted(
            <<Test as Config>::RuntimeOrigin>::root(),
            target,
            true
        ));

        let owner_share = emission_fraction(10, 100);
        let validator = emission_fraction(40, 100);
        let share = emission_fraction(5, 100);
        let split = EmissionSplit::truncate_from(vec![
            (EmissionSlot::Owner, owner_share),
            (EmissionSlot::Validator, validator),
            (
                EmissionSlot::Miner,
                EMISSION_WEIGHT_ONE
                    .saturating_sub(owner_share)
                    .saturating_sub(validator)
                    .saturating_sub(share),
            ),
            (EmissionSlot::Gamma { netuid: target }, share),
        ]);

        assert_noop!(
            AdminUtils::sudo_set_subnet_emission_weights_v2(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(99)),
                netuid,
                split.clone()
            ),
            DispatchError::BadOrigin
        );
        assert_ok!(AdminUtils::sudo_set_subnet_emission_weights_v2(
            <<Test as Config>::RuntimeOrigin>::signed(owner),
            netuid,
            split.clone()
        ));
        assert_eq!(
            SubnetGammaEmission::<Test>::get(netuid).into_inner(),
            vec![(target, share)]
        );

        // The owner shares the configured limit with the fixed-slot setter; root is not limited.
        let (uids, values) = emission_weights_full(owner_share, validator);
        assert_noop!(
            AdminUtils::sudo_set_subnet_emission_weights(
                <<Test as Config>::RuntimeOrigin>::signed(owner),
                netuid,
                uids,
                values
            ),
            SubtensorError::<Test>::TxRateLimitExceeded
        );
        assert_ok!(AdminUtils::sudo_set_subnet_emission_weights_v2(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            split
        ));

        // Removing the target from the whitelist returns its share to the miners.
        assert_ok!(AdminUtils::sudo_set_subnet_gamma_emission_whitelisted(
            <<Test as Config>::RuntimeOrigin>::root(),
            target,
            false
        ));
        assert!(SubnetGammaEmission::<Test>::get(netuid).is_empty());
        assert_eq!(
            SubtensorModule::get_subnet_emission_weights(netuid),
            [
                0,
                0,
                owner_share,
                validator,
                EMISSION_WEIGHT_ONE
                    .saturating_sub(owner_share)
                    .saturating_sub(validator)
            ]
        );
    });
}

#[test]
fn test_sudo_set_subnet_gamma_emission_whitelisted() {
    new_test_ext().execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 10);
        assert_noop!(
            AdminUtils::sudo_set_subnet_gamma_emission_whitelisted(
                <<Test as Config>::RuntimeOrigin>::signed(U256::from(1)),
                netuid,
                true
            ),
            DispatchError::BadOrigin
        );

        assert_ok!(AdminUtils::sudo_set_subnet_gamma_emission_whitelisted(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            true
        ));
        assert!(SubnetGammaEmissionWhitelisted::<Test>::get(netuid));
        frame_system::Pallet::<Test>::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::SubnetGammaEmissionWhitelistedSet {
                netuid,
                whitelisted: true,
            },
        ));
        assert_ok!(AdminUtils::sudo_set_subnet_gamma_emission_whitelisted(
            <<Test as Config>::RuntimeOrigin>::root(),
            netuid,
            false
        ));
        assert!(!SubnetGammaEmissionWhitelisted::<Test>::get(netuid));

        // The root subnet and missing subnets are refused.
        add_network(NetUid::ROOT, 10);
        assert_noop!(
            AdminUtils::sudo_set_subnet_gamma_emission_whitelisted(
                <<Test as Config>::RuntimeOrigin>::root(),
                NetUid::ROOT,
                true
            ),
            Error::<Test>::NotPermittedOnRootSubnet
        );
        assert_noop!(
            AdminUtils::sudo_set_subnet_gamma_emission_whitelisted(
                <<Test as Config>::RuntimeOrigin>::root(),
                NetUid::from(99),
                true
            ),
            Error::<Test>::SubnetDoesNotExist
        );
    });
}

use crate::PQ_POP_SIGNATURE_LEN;
use frame_support::BoundedVec;
use sp_runtime::traits::ConstU32;
use subtensor_pq_consensus::PqAuthorityId as AuraId;

type TestAuthority = Result<
    (
        U256,
        AuraId,
        BoundedVec<u8, ConstU32<PQ_POP_SIGNATURE_LEN>>,
        GrandpaId,
        BoundedVec<u8, ConstU32<PQ_POP_SIGNATURE_LEN>>,
    ),
    (),
>;

fn pq_test_authority_for_account(
    seed: u8,
    account: U256,
    scheme: subtensor_pq_consensus::ConsensusSchemeId,
) -> TestAuthority {
    let aura_raw_seed = [seed; 32];
    let grandpa_raw_seed = [seed.wrapping_add(128); 32];
    let (aura_seed_buf, grandpa_seed_buf);
    let (aura_seed, grandpa_seed): (&[u8], &[u8]) =
        if scheme == subtensor_pq_consensus::ConsensusSchemeId::SlhDsaShake128s {
            aura_seed_buf = subtensor_pq_consensus::derive_seed(&aura_raw_seed);
            grandpa_seed_buf = subtensor_pq_consensus::derive_seed(&grandpa_raw_seed);
            (&aura_seed_buf, &grandpa_seed_buf)
        } else {
            (&aura_raw_seed, &grandpa_raw_seed)
        };
    let aura_public = scheme.public_from_seed(aura_seed).ok_or(())?;
    let grandpa_public = scheme.public_from_seed(grandpa_seed).ok_or(())?;
    let account_encoded = account.encode();
    let aura_msg = subtensor_pq_consensus::pop_message(&account_encoded, &aura_public);
    let grandpa_msg = subtensor_pq_consensus::pop_message(&account_encoded, &grandpa_public);
    let aura_pop = BoundedVec::truncate_from(
        scheme
            .sign(
                aura_seed,
                &aura_msg,
                subtensor_pq_consensus::POP_ACCOUNT_CONTEXT,
                None,
            )
            .ok_or(())?,
    );
    let grandpa_pop = BoundedVec::truncate_from(
        scheme
            .sign(
                grandpa_seed,
                &grandpa_msg,
                subtensor_pq_consensus::POP_ACCOUNT_CONTEXT,
                None,
            )
            .ok_or(())?,
    );
    let aura = AuraId::new(scheme, aura_public).ok_or(())?;
    let grandpa = GrandpaId::new(scheme, grandpa_public).ok_or(())?;
    Ok((account, aura, aura_pop, grandpa, grandpa_pop))
}

fn pq_test_authority(seed: u8, scheme: subtensor_pq_consensus::ConsensusSchemeId) -> TestAuthority {
    pq_test_authority_for_account(seed, U256::from(seed as u64), scheme)
}

fn staged_pq_expected_roster()
-> BoundedVec<(U256, AuraId, GrandpaId), <Test as crate::Config>::MaxAuthorities> {
    BoundedVec::truncate_from(
        crate::PqAuthorityRegistrations::<Test>::get()
            .into_iter()
            .map(|entry| (entry.account, entry.aura, entry.grandpa))
            .collect::<Vec<_>>(),
    )
}

fn stage_pq_test_authority_with_scheme(
    seed: u8,
    scheme: subtensor_pq_consensus::ConsensusSchemeId,
) -> Result<(), ()> {
    let (account, aura, aura_pop, grandpa, grandpa_pop) = pq_test_authority(seed, scheme)?;
    assert_ok!(AdminUtils::register_pq_authority(
        RuntimeOrigin::root(),
        account,
        aura,
        aura_pop,
        grandpa,
        grandpa_pop,
    ));
    Ok(())
}

fn stage_pq_test_authority(seed: u8) -> Result<(), ()> {
    stage_pq_test_authority_with_scheme(seed, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)
}

// Initial PQ handoff must not strand v498 nodes, and governance must be able to cancel while Aura is classical.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn first_pq_grandpa_signal_waits_for_aura_and_can_still_be_cancelled() -> Result<(), ()> {
    new_test_ext().execute_with(|| {
        MockAuraAuthorities::set(&vec![AuraId::from([99; 32])]);
        MockAura::advance_slot(1);
        stage_pq_test_authority(1)?;
        assert_noop!(
            AdminUtils::activate_pq_consensus(
                RuntimeOrigin::root(),
                2.into(),
                1,
                staged_pq_expected_roster(),
            ),
            Error::<Test>::PqAuraSlotNotInFuture
        );
        assert_noop!(
            AdminUtils::force_activate_pq_consensus(
                RuntimeOrigin::root(),
                5.into(),
                1,
                0,
                staged_pq_expected_roster(),
            ),
            Error::<Test>::PqConsensusAuthorityChangeForbidden
        );
        assert_ok!(AdminUtils::activate_pq_consensus(
            RuntimeOrigin::root(),
            5.into(),
            1,
            staged_pq_expected_roster(),
        ));
        System::set_block_number(2);
        MockAura::advance_slot(2);
        AdminUtils::on_initialize(2);
        Grandpa::on_finalize(2);
        assert!(crate::PendingGrandpaRotation::<Test>::exists());
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 0);
        assert_ok!(AdminUtils::cancel_pq_consensus_activation(
            RuntimeOrigin::root()
        ));
        assert!(crate::PqAuraFromSlot::<Test>::get().is_none());
        Ok(())
    })
}

#[test]
fn pq_activation_delays_aura_and_accounts_and_can_cancel_before_enactment() -> Result<(), ()> {
    new_test_ext().execute_with(|| {
        let legacy = AuraId::from([99; 32]);
        MockAuraAuthorities::set(&vec![legacy.clone()]);
        pallet_grandpa::CurrentSetId::<Test>::put(7);
        stage_pq_test_authority(1)?;
        let (account, aura, _, grandpa, _) =
            pq_test_authority(1, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;
        // Staging must not touch live AuthorityAccount (#56).
        assert!(crate::AuthorityAccount::<Test>::get(&aura).is_none());

        assert_ok!(AdminUtils::activate_pq_consensus(
            RuntimeOrigin::root(),
            crate::Slot::from(5),
            3,
            staged_pq_expected_roster(),
        ));
        // Live Aura authorities, AuthorityAccount, and GRANDPA CurrentSetId/PendingChange are untouched before enactment (#2, #4, #7, #56).
        assert_eq!(MockAuraAuthorities::get(), vec![legacy.clone()]);
        assert_eq!(
            MockAuraPendingAuthorities::get(),
            Some((crate::Slot::from(5), vec![aura.clone()]))
        );
        assert!(crate::AuthorityAccount::<Test>::get(&aura).is_none());
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 7);
        assert!(pallet_grandpa::PendingChange::<Test>::get().is_none());
        assert_eq!(
            crate::PendingGrandpaRotation::<Test>::get(),
            Some((4, vec![(grandpa.clone(), 1)], true))
        );
        assert_eq!(
            crate::PqAuraFromSlot::<Test>::get(),
            Some(crate::Slot::from(5))
        );
        assert_eq!(crate::PqGrandpaFromSetId::<Test>::get(), Some(8));
        // Account resolution previews pending account at or after enact_slot (#2, #56).
        assert_eq!(
            AdminUtils::resolve_authority_account(&aura, Some(crate::Slot::from(4))),
            None
        );
        assert_eq!(
            AdminUtils::resolve_authority_account(&aura, Some(crate::Slot::from(5))),
            Some(account)
        );

        // Cancellation before enactment clears all pending state and restores initial boundaries.
        assert_ok!(AdminUtils::cancel_pq_consensus_activation(
            RuntimeOrigin::root()
        ));
        assert_eq!(MockAuraAuthorities::get(), vec![legacy]);
        assert!(MockAuraPendingAuthorities::get().is_none());
        assert!(crate::PendingAuraAccounts::<Test>::get().is_none());
        assert!(crate::PendingGrandpaRotation::<Test>::get().is_none());
        assert!(crate::AuthorityAccount::<Test>::get(&aura).is_none());
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 7);
        assert!(pallet_grandpa::PendingChange::<Test>::get().is_none());
        assert!(crate::PqAuraFromSlot::<Test>::get().is_none());
        assert!(crate::PqGrandpaFromSetId::<Test>::get().is_none());
        // Idempotent when nothing is pending and PQ is not active.
        assert_ok!(AdminUtils::cancel_pq_consensus_activation(
            RuntimeOrigin::root()
        ));
        Ok(())
    })
}

#[test]
fn pq_activation_signals_grandpa_with_zero_delay_at_enact_block_then_cannot_cancel()
-> Result<(), ()> {
    new_test_ext().execute_with(|| {
        MockAuraAuthorities::set(&vec![AuraId::from([99; 32])]);
        stage_pq_test_authority(2)?;
        let (account, aura, _, grandpa, _) =
            pq_test_authority(2, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;
        System::set_block_number(1);
        assert_ok!(AdminUtils::activate_pq_consensus(
            RuntimeOrigin::root(),
            crate::Slot::from(5),
            3,
            staged_pq_expected_roster(),
        ));
        // Blocks 1..3: GRANDPA has not signaled yet, CurrentSetId stays 0, Authorities unchanged.
        Grandpa::on_finalize(1);
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 0);
        assert!(pallet_grandpa::PendingChange::<Test>::get().is_none());

        System::set_block_number(2);
        AdminUtils::on_initialize(2);
        Grandpa::on_finalize(2);
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 0);

        // Block 4 == 1 + 3: AdminUtils::on_initialize schedules delay == 0, Grandpa::on_finalize emits delay == 0 digest and enacts atomically (#4, #7).
        System::set_block_number(4);
        MockAura::advance_slot(5);
        AdminUtils::on_initialize(4);
        assert_eq!(MockAuraAuthorities::get(), vec![aura.clone()]);
        assert_eq!(crate::AuthorityAccount::<Test>::get(&aura), Some(account));
        assert!(crate::PendingAuraAccounts::<Test>::get().is_none());
        assert!(crate::PendingGrandpaRotation::<Test>::get().is_none());

        Grandpa::on_finalize(4);
        let expected = sp_consensus_grandpa::ConsensusLog::<u64>::ScheduledChange(
            sp_consensus_grandpa::ScheduledChange {
                next_authorities: vec![(grandpa.clone(), 1)],
                delay: 0,
            },
        );
        assert!(System::digest().logs.iter().any(|log| match log {
            sp_runtime::generic::DigestItem::Consensus(id, bytes)
                if *id == sp_consensus_grandpa::GRANDPA_ENGINE_ID =>
            {
                sp_consensus_grandpa::ConsensusLog::<u64>::decode(&mut bytes.as_slice())
                    .is_ok_and(|actual| actual == expected)
            }
            _ => false,
        }));
        assert_eq!(Grandpa::grandpa_authorities(), vec![(grandpa, 1)]);
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 1);
        assert!(pallet_grandpa::PendingChange::<Test>::get().is_none());

        System::set_block_number(5);
        assert_noop!(
            AdminUtils::cancel_pq_consensus_activation(RuntimeOrigin::root()),
            Error::<Test>::PqConsensusChangeAlreadySignaled
        );
        Ok(())
    })
}

#[test]
fn pq_rotation_supports_all_four_schemes_validator_add_remove_and_cancellation() -> Result<(), ()> {
    new_test_ext().execute_with(|| {
        let legacy = AuraId::from([99; 32]);
        MockAuraAuthorities::set(&vec![legacy]);
        // Initial activation with SLH-DSA-SHAKE-128s (#8) + ML-DSA-44 (#11: changing validator count from 1 -> 2!).
        stage_pq_test_authority_with_scheme(
            1,
            subtensor_pq_consensus::ConsensusSchemeId::SlhDsaShake128s,
        )?;
        stage_pq_test_authority_with_scheme(2, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;
        assert_ok!(AdminUtils::activate_pq_consensus(
            RuntimeOrigin::root(),
            7.into(),
            3,
            staged_pq_expected_roster(),
        ));
        let (acc1, first_slh, _, first_slh_grandpa, _) = pq_test_authority(
            1,
            subtensor_pq_consensus::ConsensusSchemeId::SlhDsaShake128s,
        )?;
        let (acc2, first_ml44, _, _, _) =
            pq_test_authority(2, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;
        System::set_block_number(4);
        MockAura::advance_slot(7);
        AdminUtils::on_initialize(4);
        Grandpa::on_finalize(4);
        assert_eq!(
            MockAuraAuthorities::get(),
            vec![first_slh.clone(), first_ml44]
        );
        assert_eq!(crate::AuthorityAccount::<Test>::get(&first_slh), Some(acc1));
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 1);
        assert_eq!(crate::PqAuraFromSlot::<Test>::get(), Some(7.into()));
        assert_eq!(crate::PqGrandpaFromSetId::<Test>::get(), Some(1));

        // Second rotation: retain existing validator 1 (with updated payout account!) + replace validator 2 with ML-DSA-65 + add ML-DSA-87 (#8, #11, #56).
        System::set_block_number(5);
        let new_acc1 = U256::from(1001u64);
        let (_, _, first_slh_pop, _, first_slh_grandpa_pop) = pq_test_authority_for_account(
            1,
            new_acc1,
            subtensor_pq_consensus::ConsensusSchemeId::SlhDsaShake128s,
        )?;
        assert_ok!(AdminUtils::register_pq_authority(
            RuntimeOrigin::root(),
            new_acc1,
            first_slh.clone(),
            first_slh_pop,
            first_slh_grandpa,
            first_slh_grandpa_pop,
        ));
        stage_pq_test_authority_with_scheme(3, subtensor_pq_consensus::ConsensusSchemeId::MlDsa65)?;
        stage_pq_test_authority_with_scheme(4, subtensor_pq_consensus::ConsensusSchemeId::MlDsa87)?;
        // Live payout for validator 1 must still be acc1 while staged (#56).
        assert_eq!(crate::AuthorityAccount::<Test>::get(&first_slh), Some(acc1));

        assert_ok!(AdminUtils::activate_pq_consensus(
            RuntimeOrigin::root(),
            100.into(),
            4,
            staged_pq_expected_roster(),
        ));
        // Boundaries stay monotonic (#2), live payouts untouched before slot 100 (#56), CurrentSetId still 1 (#7).
        assert_eq!(crate::PqAuraFromSlot::<Test>::get(), Some(7.into()));
        assert_eq!(crate::PqGrandpaFromSetId::<Test>::get(), Some(1));
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 1);
        assert_eq!(crate::AuthorityAccount::<Test>::get(&first_slh), Some(acc1));
        assert_eq!(
            AdminUtils::resolve_authority_account(&first_slh, Some(99.into())),
            Some(acc1)
        );
        assert_eq!(
            AdminUtils::resolve_authority_account(&first_slh, Some(100.into())),
            Some(new_acc1)
        );

        // Cancelling the PQ->PQ rotation preserves active boundaries and live state!
        assert_ok!(AdminUtils::cancel_pq_consensus_activation(
            RuntimeOrigin::root()
        ));
        assert_eq!(crate::PqAuraFromSlot::<Test>::get(), Some(7.into()));
        assert_eq!(crate::PqGrandpaFromSetId::<Test>::get(), Some(1));
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 1);
        assert_eq!(crate::AuthorityAccount::<Test>::get(&first_slh), Some(acc1));
        assert_eq!(
            crate::AuthorityAccount::<Test>::get(AuraId::from([99; 32])),
            None
        );
        let _ = acc2;
        Ok(())
    })
}

#[test]
fn force_activate_pq_consensus_recovers_post_pq_and_checks_overflow() -> Result<(), ()> {
    new_test_ext().execute_with(|| {
        MockAuraAuthorities::set(&vec![AuraId::from([99; 32])]);
        stage_pq_test_authority(1)?;
        assert_ok!(AdminUtils::activate_pq_consensus(
            RuntimeOrigin::root(),
            5.into(),
            2,
            staged_pq_expected_roster(),
        ));
        System::set_block_number(3);
        MockAura::advance_slot(5);
        AdminUtils::on_initialize(3);
        Grandpa::on_finalize(3);
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 1);

        // Stage replacement validator for forced recovery.
        System::set_block_number(10);
        stage_pq_test_authority(2)?;
        let (acc2, aura2, _, grandpa2, _) =
            pq_test_authority(2, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;

        // Overflow on delay or 2*delay must fail before mutating state (#54).
        assert_noop!(
            AdminUtils::force_activate_pq_consensus(
                RuntimeOrigin::root(),
                10.into(),
                u64::MAX,
                8,
                staged_pq_expected_roster(),
            ),
            sp_runtime::ArithmeticError::Overflow
        );
        assert_noop!(
            AdminUtils::force_activate_pq_consensus(
                RuntimeOrigin::root(),
                10.into(),
                u64::MAX / 2 + 1,
                8,
                staged_pq_expected_roster(),
            ),
            sp_runtime::ArithmeticError::Overflow
        );
        assert_eq!(crate::PqAuthorityRegistrations::<Test>::get().len(), 1);

        // Valid forced PQ recovery post-PQ (#38).
        assert_ok!(AdminUtils::force_activate_pq_consensus(
            RuntimeOrigin::root(),
            10.into(),
            2,
            8,
            staged_pq_expected_roster(),
        ));
        assert_eq!(crate::PqAuraFromSlot::<Test>::get(), Some(5.into()));
        assert_eq!(crate::PqGrandpaFromSetId::<Test>::get(), Some(1));
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 1);

        // On block 10 finalize, ForcedChange digest is emitted; on block 12 finalize, it enacts.
        Grandpa::on_finalize(10);
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 1);
        System::set_block_number(12);
        MockAura::advance_slot(10);
        AdminUtils::on_initialize(12);
        Grandpa::on_finalize(12);
        assert_eq!(MockAuraAuthorities::get(), vec![aura2.clone()]);
        assert_eq!(crate::AuthorityAccount::<Test>::get(&aura2), Some(acc2));
        assert_eq!(Grandpa::grandpa_authorities(), vec![(grandpa2, 1)]);
        assert_eq!(pallet_grandpa::CurrentSetId::<Test>::get(), 2);
        Ok(())
    })
}

// PROTECTED_REGRESSION: a partially rotated validator roster must continue authoring and finalizing; changes require explicit human approval.
#[test]
fn existing_rotation_calls_enact_registered_batches_in_the_same_block() -> Result<(), ()> {
    new_test_ext().execute_with(|| {
        let mut aura: Vec<_> = (0..20).map(|i| AuraId::from([i; 32])).collect();
        let mut grandpa: Vec<_> = (0..20).map(|i| (GrandpaId::from([i; 32]), 1)).collect();
        MockAuraAuthorities::set(&aura);
        for batch in 0..4 {
            let block = 1 + batch as u64;
            System::set_block_number(block);
            MockAura::advance_slot(block);
            for i in batch * 5..(batch + 1) * 5 {
                let (account, author, pop, voter, voter_pop) =
                    pq_test_authority(i as u8, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;
                assert_ok!(AdminUtils::register_pq_authority(
                    RuntimeOrigin::root(),
                    account,
                    author.clone(),
                    pop,
                    voter.clone(),
                    voter_pop
                ));
                *aura.get_mut(i).ok_or(())? = author;
                *grandpa.get_mut(i).ok_or(())? = (voter, 1);
            }
            assert_ok!(AdminUtils::swap_authorities(
                RuntimeOrigin::root(),
                BoundedVec::truncate_from(aura.clone())
            ));
            assert_ok!(AdminUtils::schedule_grandpa_change(
                RuntimeOrigin::root(),
                grandpa.clone(),
                0,
                None
            ));
            Grandpa::on_finalize(block);
            assert_eq!(Grandpa::current_set_id(), block);
            assert_eq!(Grandpa::grandpa_authorities(), grandpa);
            assert_eq!(MockAuraAuthorities::get(), aura);
            assert!(crate::PqAuthorityRegistrations::<Test>::get().is_empty());
        }
        Ok(())
    })
}

#[test]
fn legacy_admin_calls_reject_pq_empty_duplicate_and_zero_weight_inputs() -> Result<(), ()> {
    new_test_ext().execute_with(|| {
        let (_, pq_aura, _, pq_grandpa, _) =
            pq_test_authority(1, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;
        let legacy_a = AuraId::from([1u8; 32]);
        let legacy_b = GrandpaId::from([2u8; 32]);

        // swap_authorities validations (#39)
        assert_noop!(
            AdminUtils::swap_authorities(RuntimeOrigin::root(), BoundedVec::new()),
            Error::<Test>::InvalidValue
        );
        assert_noop!(
            AdminUtils::swap_authorities(
                RuntimeOrigin::root(),
                BoundedVec::truncate_from(vec![pq_aura]),
            ),
            Error::<Test>::PqConsensusAuthorityChangeForbidden
        );
        assert_noop!(
            AdminUtils::swap_authorities(
                RuntimeOrigin::root(),
                BoundedVec::truncate_from(vec![legacy_a.clone(), legacy_a.clone()]),
            ),
            Error::<Test>::DuplicatePqAuthority
        );
        assert_ok!(AdminUtils::swap_authorities(
            RuntimeOrigin::root(),
            BoundedVec::truncate_from(vec![legacy_a]),
        ));

        // schedule_grandpa_change validations (#39)
        assert_noop!(
            AdminUtils::schedule_grandpa_change(RuntimeOrigin::root(), vec![], 0, None),
            Error::<Test>::InvalidValue
        );
        assert_noop!(
            AdminUtils::schedule_grandpa_change(
                RuntimeOrigin::root(),
                vec![(legacy_b.clone(), 0)],
                0,
                None,
            ),
            Error::<Test>::InvalidValue
        );
        assert_noop!(
            AdminUtils::schedule_grandpa_change(
                RuntimeOrigin::root(),
                vec![(pq_grandpa, 1)],
                0,
                None,
            ),
            Error::<Test>::PqConsensusAuthorityChangeForbidden
        );
        assert_noop!(
            AdminUtils::schedule_grandpa_change(
                RuntimeOrigin::root(),
                vec![(legacy_b.clone(), 1), (legacy_b.clone(), 1)],
                0,
                None,
            ),
            Error::<Test>::DuplicatePqAuthority
        );
        let too_many = (0u8..33)
            .map(|i| (GrandpaId::from([i; 32]), 1))
            .collect::<Vec<_>>();
        assert_noop!(
            AdminUtils::schedule_grandpa_change(RuntimeOrigin::root(), too_many, 0, None),
            Error::<Test>::InvalidValue
        );

        // Valid legacy schedule succeeds and blocks during PendingGrandpaRotation.
        stage_pq_test_authority(3)?;
        assert_ok!(AdminUtils::activate_pq_consensus(
            RuntimeOrigin::root(),
            5.into(),
            3,
            staged_pq_expected_roster(),
        ));
        assert_noop!(
            AdminUtils::schedule_grandpa_change(
                RuntimeOrigin::root(),
                vec![(legacy_b, 1)],
                0,
                None,
            ),
            Error::<Test>::PqConsensusAuthorityChangeForbidden
        );
        Ok(())
    })
}

#[test]
fn staged_registration_management_and_overflow_checks_work() -> Result<(), ()> {
    new_test_ext().execute_with(|| {
        let (acc1, aura1, aura1_pop, grandpa1, grandpa1_pop) =
            pq_test_authority(1, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;
        let (acc2, aura2, aura2_pop, grandpa2, grandpa2_pop) =
            pq_test_authority(2, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;

        // Reject identical aura == grandpa (#55).
        assert_noop!(
            AdminUtils::register_pq_authority(
                RuntimeOrigin::root(),
                acc1,
                aura1.clone(),
                aura1_pop.clone(),
                aura1.clone(),
                aura1_pop.clone(),
            ),
            Error::<Test>::DuplicatePqAuthority
        );

        assert_ok!(AdminUtils::register_pq_authority(
            RuntimeOrigin::root(),
            acc1,
            aura1.clone(),
            aura1_pop.clone(),
            grandpa1.clone(),
            grandpa1_pop.clone(),
        ));
        assert_ok!(AdminUtils::register_pq_authority(
            RuntimeOrigin::root(),
            acc2,
            aura2.clone(),
            aura2_pop,
            grandpa2,
            grandpa2_pop,
        ));
        assert_eq!(crate::PqAuthorityRegistrations::<Test>::get().len(), 2);

        // Duplicate account rejected (#55).
        let (_, aura3, aura3_pop, grandpa3, grandpa3_pop) = pq_test_authority_for_account(
            3,
            acc1,
            subtensor_pq_consensus::ConsensusSchemeId::MlDsa44,
        )?;
        assert_noop!(
            AdminUtils::register_pq_authority(
                RuntimeOrigin::root(),
                acc1,
                aura3,
                aura3_pop,
                grandpa3,
                grandpa3_pop,
            ),
            Error::<Test>::DuplicatePqAuthority
        );

        // Overflow on now + grandpa_change_delay rejected before mutating state (#54).
        assert_noop!(
            AdminUtils::activate_pq_consensus(
                RuntimeOrigin::root(),
                5.into(),
                u64::MAX,
                staged_pq_expected_roster(),
            ),
            sp_runtime::ArithmeticError::Overflow
        );
        assert_eq!(crate::PqAuthorityRegistrations::<Test>::get().len(), 2);

        // Remove single staged registration (#55).
        assert_ok!(AdminUtils::remove_pq_authority(
            RuntimeOrigin::root(),
            aura1.clone()
        ));
        assert_eq!(crate::PqAuthorityRegistrations::<Test>::get().len(), 1);
        assert_eq!(
            crate::PqAuthorityRegistrations::<Test>::get()
                .first()
                .map(|entry| entry.aura.clone()),
            Some(aura2)
        );
        // Removing missing entry fails cleanly.
        assert_noop!(
            AdminUtils::remove_pq_authority(RuntimeOrigin::root(), aura1.clone()),
            Error::<Test>::InvalidValue
        );

        // Clear remaining registrations (#55).
        assert_ok!(AdminUtils::clear_pq_authority_registrations(
            RuntimeOrigin::root()
        ));
        assert!(crate::PqAuthorityRegistrations::<Test>::get().is_empty());

        // Re-registering after removal succeeds; staging while activation is pending fails (#55).
        assert_ok!(AdminUtils::register_pq_authority(
            RuntimeOrigin::root(),
            acc1,
            aura1,
            aura1_pop,
            grandpa1,
            grandpa1_pop,
        ));
        assert_ok!(AdminUtils::activate_pq_consensus(
            RuntimeOrigin::root(),
            5.into(),
            3,
            staged_pq_expected_roster(),
        ));
        let (acc4, aura4, aura4_pop, grandpa4, grandpa4_pop) =
            pq_test_authority(4, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;
        assert_noop!(
            AdminUtils::register_pq_authority(
                RuntimeOrigin::root(),
                acc4,
                aura4,
                aura4_pop,
                grandpa4,
                grandpa4_pop,
            ),
            Error::<Test>::PqConsensusAlreadyActivated
        );
        Ok(())
    })
}

#[test]
fn force_recovery_roster_can_be_staged_between_aura_activation_and_grandpa_signal() -> Result<(), ()>
{
    new_test_ext().execute_with(|| {
        MockAuraAuthorities::set(&vec![AuraId::from([99; 32])]);
        stage_pq_test_authority(1)?;
        System::set_block_number(1);
        // Aura activates at slot 5 while GRANDPA waits until block 11 (delay 10).
        assert_ok!(AdminUtils::activate_pq_consensus(
            RuntimeOrigin::root(),
            5.into(),
            10,
            staged_pq_expected_roster(),
        ));

        // Advance to block 3, slot 5: Aura activates, PendingAuraAccounts clears,
        // while PendingGrandpaRotation remains pending until block 11.
        System::set_block_number(3);
        MockAura::advance_slot(5);
        AdminUtils::on_initialize(3);
        assert!(crate::PendingAuraAccounts::<Test>::get().is_none());
        assert!(MockAuraPendingAuthorities::get().is_none());
        assert!(crate::PendingGrandpaRotation::<Test>::get().is_some());
        assert!(pallet_grandpa::PendingChange::<Test>::get().is_none());

        // Normal cancellation and normal re-activation remain rejected once Aura activated.
        assert_noop!(
            AdminUtils::cancel_pq_consensus_activation(RuntimeOrigin::root()),
            Error::<Test>::PqConsensusChangeAlreadySignaled
        );
        assert_noop!(
            AdminUtils::activate_pq_consensus(
                RuntimeOrigin::root(),
                10.into(),
                2,
                staged_pq_expected_roster(),
            ),
            Error::<Test>::PqConsensusChangeAlreadySignaled
        );

        // Governance must be able to stage a replacement roster and trigger forced recovery (#38).
        stage_pq_test_authority(2)?;
        let (acc2, aura2, _, grandpa2, _) =
            pq_test_authority(2, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;
        assert_ok!(AdminUtils::force_activate_pq_consensus(
            RuntimeOrigin::root(),
            10.into(),
            2,
            2,
            staged_pq_expected_roster(),
        ));
        assert!(crate::PendingGrandpaRotation::<Test>::get().is_none());
        assert!(pallet_grandpa::PendingChange::<Test>::get().is_some());

        Grandpa::on_finalize(3);
        System::set_block_number(5);
        MockAura::advance_slot(10);
        AdminUtils::on_initialize(5);
        Grandpa::on_finalize(5);
        assert_eq!(MockAuraAuthorities::get(), vec![aura2.clone()]);
        assert_eq!(crate::AuthorityAccount::<Test>::get(&aura2), Some(acc2));
        assert_eq!(Grandpa::grandpa_authorities(), vec![(grandpa2, 1)]);
        Ok(())
    })
}

// Governance must be able to stage a replacement roster and invoke
// forced recovery from an older runtime snapshot where GRANDPA
// had already signaled while Aura was waiting for its activation slot.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn force_recovery_roster_can_be_staged_between_grandpa_signal_and_aura_activation() -> Result<(), ()>
{
    new_test_ext().execute_with(|| {
        MockAuraAuthorities::set(&vec![AuraId::from([99; 32])]);
        stage_pq_test_authority(1)?;
        System::set_block_number(1);
        MockAura::advance_slot(1);
        // The earliest GRANDPA signal block is 3, while Aura waits until slot 20.
        assert_ok!(AdminUtils::activate_pq_consensus(
            RuntimeOrigin::root(),
            20.into(),
            2,
            staged_pq_expected_roster(),
        ));
        assert_eq!(crate::PqAuraFromSlot::<Test>::get(), Some(20.into()));
        assert_eq!(crate::PqGrandpaFromSetId::<Test>::get(), Some(1));

        // The current runtime defers the signal even when its block delay has expired.
        System::set_block_number(3);
        MockAura::advance_slot(3);
        AdminUtils::on_initialize(3);
        assert!(crate::PendingGrandpaRotation::<Test>::exists());
        assert!(pallet_grandpa::PendingChange::<Test>::get().is_none());

        // Recreate the storage and digest left by the previous runtime at this
        // point, then exercise recovery using only the current implementation.
        let (_, previous_roster, _) = crate::PendingGrandpaRotation::<Test>::take().ok_or(())?;
        assert_ok!(Grandpa::schedule_change(previous_roster, 0, None));
        // While GRANDPA still has an in-flight PendingChange, staging remains blocked.
        let (acc_tmp, aura_tmp, aura_tmp_pop, grandpa_tmp, grandpa_tmp_pop) =
            pq_test_authority(9, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;
        assert_noop!(
            AdminUtils::register_pq_authority(
                RuntimeOrigin::root(),
                acc_tmp,
                aura_tmp,
                aura_tmp_pop,
                grandpa_tmp,
                grandpa_tmp_pop,
            ),
            Error::<Test>::PqConsensusAlreadyActivated
        );
        Grandpa::on_finalize(3);
        assert!(pallet_grandpa::PendingChange::<Test>::get().is_none());
        assert!(crate::PendingAuraAccounts::<Test>::get().is_some());
        assert!(MockAuraPendingAuthorities::get().is_some());

        // Block 4, slot 4: cancellation and normal re-activation remain rejected.
        System::set_block_number(4);
        MockAura::advance_slot(4);
        AdminUtils::on_initialize(4);
        assert_noop!(
            AdminUtils::cancel_pq_consensus_activation(RuntimeOrigin::root()),
            Error::<Test>::PqConsensusChangeAlreadySignaled
        );
        assert_noop!(
            AdminUtils::activate_pq_consensus(
                RuntimeOrigin::root(),
                15.into(),
                2,
                staged_pq_expected_roster(),
            ),
            Error::<Test>::PqConsensusChangeAlreadySignaled
        );

        // Governance must be able to stage a replacement roster and execute forced recovery.
        stage_pq_test_authority(2)?;
        let (acc2, aura2, _, grandpa2, _) =
            pq_test_authority(2, subtensor_pq_consensus::ConsensusSchemeId::MlDsa44)?;
        assert_ok!(AdminUtils::force_activate_pq_consensus(
            RuntimeOrigin::root(),
            15.into(),
            2,
            2,
            staged_pq_expected_roster(),
        ));
        assert_eq!(crate::PqAuraFromSlot::<Test>::get(), Some(15.into()));
        assert_eq!(crate::PqGrandpaFromSetId::<Test>::get(), Some(1));
        assert!(pallet_grandpa::PendingChange::<Test>::get().is_some());

        Grandpa::on_finalize(4);
        System::set_block_number(6);
        MockAura::advance_slot(15);
        AdminUtils::on_initialize(6);
        Grandpa::on_finalize(6);
        assert_eq!(MockAuraAuthorities::get(), vec![aura2.clone()]);
        assert_eq!(crate::AuthorityAccount::<Test>::get(&aura2), Some(acc2));
        assert_eq!(Grandpa::grandpa_authorities(), vec![(grandpa2, 1)]);
        Ok(())
    })
}

// Cancelling after GRANDPA rotates independently must leave classical Aura able to author.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn cancellation_restores_classical_aura_when_grandpa_is_already_pq() -> Result<(), ()> {
    new_test_ext().execute_with(|| {
        let old_author = AuraId::from([99; 32]);
        MockAuraAuthorities::set(&vec![old_author.clone()]);
        MockAura::advance_slot(1);
        System::set_block_number(1);
        let scheme = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44;
        let (_, _, _, voter, _) = pq_test_authority(1, scheme)?;
        stage_pq_test_authority(1)?;
        assert_ok!(AdminUtils::schedule_grandpa_change(
            RuntimeOrigin::root(),
            vec![(voter.clone(), 1)],
            0,
            None
        ));
        Grandpa::on_finalize(1);
        assert_eq!(Grandpa::grandpa_authorities(), vec![(voter.clone(), 1)]);
        assert_eq!(crate::PqGrandpaFromSetId::<Test>::get(), Some(1));

        System::set_block_number(2);
        MockAura::advance_slot(2);
        assert_ok!(AdminUtils::activate_pq_consensus(
            RuntimeOrigin::root(),
            5.into(),
            3,
            staged_pq_expected_roster(),
        ));
        assert!(AdminUtils::pq_aura_required(5.into()));
        assert_ok!(AdminUtils::cancel_pq_consensus_activation(
            RuntimeOrigin::root()
        ));

        System::set_block_number(5);
        MockAura::advance_slot(5);
        AdminUtils::on_initialize(5);
        Grandpa::on_finalize(5);
        assert!(!AdminUtils::pq_aura_required(5.into()));
        assert_eq!(MockAuraAuthorities::get(), vec![old_author]);
        assert_eq!(crate::PqGrandpaFromSetId::<Test>::get(), Some(1));
        assert_eq!(Grandpa::grandpa_authorities(), vec![(voter, 1)]);
        Ok(())
    })
}

#[test]
fn completed_batch_keys_cannot_be_reused_in_the_other_live_role() -> Result<(), ()> {
    new_test_ext().execute_with(|| {
        System::set_block_number(1);
        MockAura::advance_slot(1);
        let scheme = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44;
        let (_, author, _, voter, _) = pq_test_authority(1, scheme)?;
        stage_pq_test_authority(1)?;
        assert_ok!(AdminUtils::swap_authorities(
            RuntimeOrigin::root(),
            BoundedVec::truncate_from(vec![author.clone()])
        ));
        assert_ok!(AdminUtils::schedule_grandpa_change(
            RuntimeOrigin::root(),
            vec![(voter.clone(), 1)],
            0,
            None
        ));
        Grandpa::on_finalize(1);
        assert!(crate::PqAuthorityRegistrations::<Test>::get().is_empty());

        System::set_block_number(2);
        MockAura::advance_slot(2);
        let (_, _, author_pop_for_2, _, voter_pop_for_2) =
            pq_test_authority_for_account(1, U256::from(2), scheme)?;
        assert_ok!(AdminUtils::register_pq_authority(
            RuntimeOrigin::root(),
            U256::from(2),
            voter.clone(),
            voter_pop_for_2,
            author.clone(),
            author_pop_for_2
        ));
        assert_noop!(
            AdminUtils::swap_authorities(
                RuntimeOrigin::root(),
                BoundedVec::truncate_from(vec![author.clone(), voter.clone()])
            ),
            Error::<Test>::DuplicatePqAuthority
        );
        assert_noop!(
            AdminUtils::schedule_grandpa_change(
                RuntimeOrigin::root(),
                vec![(voter.clone(), 1), (author.clone(), 1)],
                0,
                None
            ),
            Error::<Test>::DuplicatePqAuthority
        );
        assert_eq!(MockAuraAuthorities::get(), vec![author]);
        assert_eq!(Grandpa::grandpa_authorities(), vec![(voter, 1)]);
        Ok(())
    })
}

#[test]
fn classical_preimages_round_trip_at_original_call_indices() -> Result<(), ()> {
    let keys = vec![[0u8; 32], [1; 32], [255; 32]];
    let grandpa = keys.iter().map(|key| (*key, 1u64)).collect::<Vec<_>>();
    for wire in [
        (0u8, &keys).encode(),
        (59u8, grandpa, 0u64, None::<u64>).encode(),
    ] {
        let mut input = wire.as_slice();
        let decoded = crate::Call::<Test>::decode(&mut input).map_err(|_| ())?;
        assert!(input.is_empty());
        assert_eq!(decoded.encode(), wire);
    }
    Ok(())
}

#[test]
fn retained_aura_key_applies_registered_payout_change() -> Result<(), ()> {
    new_test_ext().execute_with(|| {
        let old = U256::from(1);
        let new = U256::from(99);
        let (_, aura, pop, grandpa, voter_pop) = pq_test_authority_for_account(
            1,
            new,
            subtensor_pq_consensus::ConsensusSchemeId::MlDsa44,
        )?;
        System::set_block_number(1);
        MockAuraAuthorities::set(&vec![aura.clone()]);
        crate::AuthorityAccount::<Test>::insert(&aura, old);
        assert_ok!(AdminUtils::register_pq_authority(
            RuntimeOrigin::root(),
            new,
            aura.clone(),
            pop,
            grandpa.clone(),
            voter_pop,
        ));
        assert_ok!(AdminUtils::schedule_grandpa_change(
            RuntimeOrigin::root(),
            vec![(grandpa, 1)],
            0,
            None
        ));
        assert_eq!(crate::PqAuthorityRegistrations::<Test>::get().len(), 1);
        Grandpa::on_finalize(1);
        System::set_block_number(2);
        assert_ok!(AdminUtils::swap_authorities(
            RuntimeOrigin::root(),
            vec![aura.clone()].try_into().map_err(|_| ())?
        ));
        assert_eq!(crate::AuthorityAccount::<Test>::get(aura), Some(new));
        assert!(crate::PqAuthorityRegistrations::<Test>::get().is_empty());
        Ok(())
    })
}

#[test]
fn full_roster_activation_rejects_missing_or_leftover_registrations() -> Result<(), ()> {
    new_test_ext().execute_with(|| {
        MockAuraAuthorities::set(&vec![AuraId::from([99; 32])]);
        let scheme = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44;
        let (acc1, aura1, _, grandpa1, _) = pq_test_authority(1, scheme)?;
        let (acc2, aura2, _, grandpa2, _) = pq_test_authority(2, scheme)?;
        stage_pq_test_authority(1)?;

        // Missing intended validator (#2 not staged) must fail.
        let expected_two: BoundedVec<_, <Test as crate::Config>::MaxAuthorities> =
            BoundedVec::truncate_from(vec![
                (acc1, aura1.clone(), grandpa1.clone()),
                (acc2, aura2.clone(), grandpa2.clone()),
            ]);
        assert_noop!(
            AdminUtils::activate_pq_consensus(
                RuntimeOrigin::root(),
                5.into(),
                2,
                expected_two.clone(),
            ),
            Error::<Test>::IncompletePqAuthoritySet
        );

        // Stage #2; leftover registration (#1 still staged while only expecting #2) must fail.
        stage_pq_test_authority(2)?;
        let expected_only_two: BoundedVec<_, <Test as crate::Config>::MaxAuthorities> =
            BoundedVec::truncate_from(vec![(acc2, aura2.clone(), grandpa2.clone())]);
        assert_noop!(
            AdminUtils::activate_pq_consensus(
                RuntimeOrigin::root(),
                5.into(),
                2,
                expected_only_two,
            ),
            Error::<Test>::IncompletePqAuthoritySet
        );

        // Wrong payout account in expected roster must fail.
        let wrong_account: BoundedVec<_, <Test as crate::Config>::MaxAuthorities> =
            BoundedVec::truncate_from(vec![
                (U256::from(777), aura1.clone(), grandpa1.clone()),
                (acc2, aura2.clone(), grandpa2.clone()),
            ]);
        assert_noop!(
            AdminUtils::activate_pq_consensus(RuntimeOrigin::root(), 5.into(), 2, wrong_account),
            Error::<Test>::IncompletePqAuthoritySet
        );

        // Exact match in caller-specified order [2, 1] succeeds and preserves that Aura order.
        let reversed: BoundedVec<_, <Test as crate::Config>::MaxAuthorities> =
            BoundedVec::truncate_from(vec![
                (acc2, aura2.clone(), grandpa2),
                (acc1, aura1.clone(), grandpa1),
            ]);
        assert_ok!(AdminUtils::activate_pq_consensus(
            RuntimeOrigin::root(),
            5.into(),
            2,
            reversed,
        ));
        assert_eq!(
            MockAuraPendingAuthorities::get(),
            Some((5.into(), vec![aura2, aura1]))
        );
        Ok(())
    })
}

#[test]
fn validator_pop_must_authenticate_payout_account() -> Result<(), ()> {
    new_test_ext().execute_with(|| {
        let scheme = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44;
        let (acc1, aura1, aura1_pop, grandpa1, grandpa1_pop) = pq_test_authority(1, scheme)?;
        let wrong_account = U256::from(999);

        // Valid PoPs signed for acc1 must be rejected when paired with a different account.
        assert_noop!(
            AdminUtils::register_pq_authority(
                RuntimeOrigin::root(),
                wrong_account,
                aura1.clone(),
                aura1_pop.clone(),
                grandpa1.clone(),
                grandpa1_pop.clone(),
            ),
            Error::<Test>::InvalidPqProofOfPossession
        );

        // Legacy bare-key PoPs (signed under POP_CONTEXT over bare raw_public) must be rejected.
        let legacy_aura_pop = BoundedVec::truncate_from(
            scheme
                .sign(
                    &[1u8; 32],
                    aura1.raw_public_bytes(),
                    subtensor_pq_consensus::POP_CONTEXT,
                    None,
                )
                .ok_or(())?,
        );
        let legacy_grandpa_pop = BoundedVec::truncate_from(
            scheme
                .sign(
                    &[129u8; 32],
                    grandpa1.raw_public_bytes(),
                    subtensor_pq_consensus::POP_CONTEXT,
                    None,
                )
                .ok_or(())?,
        );
        assert_noop!(
            AdminUtils::register_pq_authority(
                RuntimeOrigin::root(),
                acc1,
                aura1.clone(),
                legacy_aura_pop,
                grandpa1.clone(),
                legacy_grandpa_pop,
            ),
            Error::<Test>::InvalidPqProofOfPossession
        );

        // Account-bound PoPs succeed for their exact authenticated account.
        assert_ok!(AdminUtils::register_pq_authority(
            RuntimeOrigin::root(),
            acc1,
            aura1,
            aura1_pop,
            grandpa1,
            grandpa1_pop,
        ));
        Ok(())
    })
}

#[test]
fn classical_grandpa_schedule_followed_by_classical_aura_swap_in_same_block_succeeds()
-> Result<(), ()> {
    new_test_ext().execute_with(|| {
        let old_aura = AuraId::from([1u8; 32]);
        let new_aura = AuraId::from([2u8; 32]);
        let new_grandpa = GrandpaId::from([3u8; 32]);
        MockAuraAuthorities::set(&vec![old_aura]);
        System::set_block_number(1);
        assert_ok!(AdminUtils::schedule_grandpa_change(
            RuntimeOrigin::root(),
            vec![(new_grandpa, 1)],
            0,
            None,
        ));
        assert!(pallet_grandpa::PendingChange::<Test>::get().is_some());
        // Pre-V500 atomic classical update order (schedule GRANDPA, then swap Aura) must work.
        assert_ok!(AdminUtils::swap_authorities(
            RuntimeOrigin::root(),
            vec![new_aura.clone()].try_into().map_err(|_| ())?,
        ));
        assert_eq!(MockAuraAuthorities::get(), vec![new_aura]);
        Ok(())
    })
}

#[test]
fn credited_flow_cutover_requires_root_and_preserves_history() {
    new_test_ext().execute_with(|| {
        let net = NetUid::from(1);
        FlowNet::<Test>::insert(net, -123);
        for origin in [RuntimeOrigin::signed(U256::from(1)), RuntimeOrigin::none()] {
            assert_noop!(
                AdminUtils::sudo_enable_flow_gate(origin),
                DispatchError::BadOrigin
            );
        }
        assert!(!FlowGateEnabled::<Test>::get());
        assert_ok!(AdminUtils::sudo_enable_flow_gate(RuntimeOrigin::root()));
        assert!(FlowGateEnabled::<Test>::get());
        assert_eq!(FlowNet::<Test>::get(net), -123);
    });
}

#[test]
fn flow_decay_setter_requires_root_and_emits_event() {
    new_test_ext().execute_with(|| {
        System::set_block_number(100);
        assert_eq!(FlowDecayRate::<Test>::get(), 432_000);
        for origin in [RuntimeOrigin::signed(U256::from(1)), RuntimeOrigin::none()] {
            assert_noop!(
                AdminUtils::sudo_set_flow_decay_rate(origin, 72_000),
                DispatchError::BadOrigin
            );
        }
        assert_noop!(
            AdminUtils::sudo_set_flow_decay_rate(RuntimeOrigin::root(), 0),
            Error::<Test>::InvalidValue
        );
        for rate in [1, u64::MAX] {
            assert_ok!(AdminUtils::sudo_set_flow_decay_rate(
                RuntimeOrigin::root(),
                rate
            ));
            assert_eq!(FlowDecayRate::<Test>::get(), rate);
        }
        assert_ok!(AdminUtils::sudo_set_flow_decay_rate(
            RuntimeOrigin::root(),
            72_000
        ));
        assert_eq!(FlowDecayRate::<Test>::get(), 72_000);
        assert_eq!(FlowDecayCheckpoint::<Test>::get().0, 100);
        System::assert_last_event(RuntimeEvent::AdminUtils(crate::Event::FlowDecayRateSet {
            blocks: 72_000,
        }));
    });
}

macro_rules! check_flow_parameter {
    ($call:ident, $storage:ident, $event:ident, $default:expr, $value:expr, [$($bad:expr),*]) => {
        #[test]
        fn $call() {
            new_test_ext().execute_with(|| {
                System::set_block_number(100);
                assert_eq!(pallet_subtensor::$storage::<Test>::get(), $default);
                for origin in [RuntimeOrigin::signed(U256::from(1)), RuntimeOrigin::none()] {
                    assert_noop!(AdminUtils::$call(origin, $value), DispatchError::BadOrigin);
                }
                $(
                    assert_noop!(AdminUtils::$call(RuntimeOrigin::root(), $bad), Error::<Test>::InvalidValue);
                )*
                assert_ok!(AdminUtils::$call(RuntimeOrigin::root(), u64::MAX));
                assert_eq!(pallet_subtensor::$storage::<Test>::get(), u64::MAX);
                assert_ok!(AdminUtils::$call(RuntimeOrigin::root(), $value));
                assert_eq!(pallet_subtensor::$storage::<Test>::get(), $value);
                System::assert_last_event(RuntimeEvent::AdminUtils(
                    crate::Event::$event { value: $value },
                ));
            });
        }
    };
}

check_flow_parameter!(
    sudo_set_flow_maturity_rate,
    FlowMaturityRate,
    FlowMaturityRateSet,
    216_000,
    72_000,
    [0]
);
check_flow_parameter!(
    sudo_set_flow_cover_cap_bps,
    FlowCoverCapBps,
    FlowCoverCapBpsSet,
    10_000,
    5_000,
    []
);
check_flow_parameter!(
    sudo_set_flow_short_min_hold,
    FlowShortMinHold,
    FlowShortMinHoldSet,
    50_400,
    5_000,
    []
);
check_flow_parameter!(
    sudo_set_flow_pending_cover_bps,
    FlowPendingCoverBps,
    FlowPendingCoverBpsSet,
    10_000,
    5_000,
    []
);
check_flow_parameter!(
    sudo_set_flow_burn_bonus_bps,
    FlowBurnBonusBps,
    FlowBurnBonusBpsSet,
    0,
    5_000,
    []
);
check_flow_parameter!(
    sudo_set_flow_lock_bonus_bps,
    FlowLockBonusBps,
    FlowLockBonusBpsSet,
    0,
    5_000,
    []
);

#[test]
fn sudo_set_flow_gate_temperature() {
    use substrate_fixed::types::U64F64;
    new_test_ext().execute_with(|| {
        System::set_block_number(100);
        assert_eq!(
            pallet_subtensor::FlowGateTemperature::<Test>::get(),
            U64F64::from_num(50)
        );
        let value = U64F64::from_num(10);
        for origin in [RuntimeOrigin::signed(U256::from(1)), RuntimeOrigin::none()] {
            assert_noop!(
                AdminUtils::sudo_set_flow_gate_temperature(origin, value),
                DispatchError::BadOrigin
            );
        }
        assert_noop!(
            AdminUtils::sudo_set_flow_gate_temperature(RuntimeOrigin::root(), U64F64::default()),
            Error::<Test>::InvalidValue
        );
        assert_ok!(AdminUtils::sudo_set_flow_gate_temperature(
            RuntimeOrigin::root(),
            U64F64::max_value()
        ));
        assert_eq!(
            pallet_subtensor::FlowGateTemperature::<Test>::get(),
            U64F64::max_value()
        );
        assert_ok!(AdminUtils::sudo_set_flow_gate_temperature(
            RuntimeOrigin::root(),
            value
        ));
        assert_eq!(pallet_subtensor::FlowGateTemperature::<Test>::get(), value);
        System::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::FlowGateTemperatureSet { value },
        ));
    });
}

#[test]
fn sudo_set_flow_price_maturity_lambda() {
    use substrate_fixed::types::U64F64;
    new_test_ext().execute_with(|| {
        System::set_block_number(100);
        assert_eq!(
            pallet_subtensor::FlowPriceMaturityLambda::<Test>::get(),
            U64F64::default()
        );
        let value = U64F64::from_num(1);
        for origin in [RuntimeOrigin::signed(U256::from(1)), RuntimeOrigin::none()] {
            assert_noop!(
                AdminUtils::sudo_set_flow_price_maturity_lambda(origin, value),
                DispatchError::BadOrigin
            );
        }
        for extreme in [U64F64::default(), U64F64::max_value(), value] {
            assert_ok!(AdminUtils::sudo_set_flow_price_maturity_lambda(
                RuntimeOrigin::root(),
                extreme
            ));
            assert_eq!(
                pallet_subtensor::FlowPriceMaturityLambda::<Test>::get(),
                extreme
            );
        }
        System::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::FlowPriceMaturityLambdaSet { value },
        ));
    });
}

#[test]
fn sudo_set_flow_price_liquidity_k() {
    new_test_ext().execute_with(|| {
        System::set_block_number(100);
        assert_eq!(pallet_subtensor::FlowPriceLiquidityK::<Test>::get(), 0);
        let value = 3_000_000_000_000u64;
        for origin in [RuntimeOrigin::signed(U256::from(1)), RuntimeOrigin::none()] {
            assert_noop!(
                AdminUtils::sudo_set_flow_price_liquidity_k(origin, value),
                DispatchError::BadOrigin
            );
        }
        for extreme in [0u64, u64::MAX, value] {
            assert_ok!(AdminUtils::sudo_set_flow_price_liquidity_k(
                RuntimeOrigin::root(),
                extreme
            ));
            assert_eq!(
                pallet_subtensor::FlowPriceLiquidityK::<Test>::get(),
                extreme
            );
        }
        System::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::FlowPriceLiquidityKSet { value },
        ));
    });
}

#[test]
fn sudo_set_emission_reserve_cap() {
    use pallet_subtensor::{EmissionReserveCap, EmissionReserveCapParams};
    new_test_ext().execute_with(|| {
        System::set_block_number(100);
        assert!(EmissionReserveCap::<Test>::get().is_off());
        for origin in [RuntimeOrigin::signed(U256::from(1)), RuntimeOrigin::none()] {
            assert_noop!(
                AdminUtils::sudo_set_emission_reserve_cap(origin, 300, 200, 50),
                DispatchError::BadOrigin
            );
        }
        // A deeper pool must not be paid at a higher rate than a shallow one.
        assert_noop!(
            AdminUtils::sudo_set_emission_reserve_cap(RuntimeOrigin::root(), 300, 50, 51),
            Error::<Test>::InvalidValue
        );
        for (first_tranche, first_bps, rest_bps) in [
            (u64::MAX, u16::MAX, u16::MAX),
            (0, 0, 0),
            (300_000_000_000, 200, 50),
        ] {
            assert_ok!(AdminUtils::sudo_set_emission_reserve_cap(
                RuntimeOrigin::root(),
                first_tranche,
                first_bps,
                rest_bps
            ));
            let params = EmissionReserveCapParams {
                first_tranche,
                first_bps,
                rest_bps,
            };
            assert_eq!(EmissionReserveCap::<Test>::get(), params);
            System::assert_last_event(RuntimeEvent::AdminUtils(
                crate::Event::EmissionReserveCapSet { params },
            ));
        }
    });
}

#[test]
fn sudo_set_price_gate_enabled() {
    new_test_ext().execute_with(|| {
        System::set_block_number(100);
        assert!(pallet_subtensor::PriceGateEnabled::<Test>::get());
        for origin in [RuntimeOrigin::signed(U256::from(1)), RuntimeOrigin::none()] {
            assert_noop!(
                AdminUtils::sudo_set_price_gate_enabled(origin, false),
                DispatchError::BadOrigin
            );
        }
        assert_ok!(AdminUtils::sudo_set_price_gate_enabled(
            RuntimeOrigin::root(),
            false
        ));
        assert!(!pallet_subtensor::PriceGateEnabled::<Test>::get());
        System::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::PriceGateEnabledSet { enabled: false },
        ));
        assert_ok!(AdminUtils::sudo_set_price_gate_enabled(
            RuntimeOrigin::root(),
            true
        ));
        assert!(pallet_subtensor::PriceGateEnabled::<Test>::get());
        System::assert_last_event(RuntimeEvent::AdminUtils(
            crate::Event::PriceGateEnabledSet { enabled: true },
        ));
    });
}

#[test]
fn gate_and_flow_setters_accept_extreme_values_only_from_root() {
    use substrate_fixed::types::U64F64;
    new_test_ext().execute_with(|| {
        macro_rules! check {
            ($call:ident,$storage:ident,$max:expr) => {{
                for origin in [RuntimeOrigin::signed(U256::from(1)), RuntimeOrigin::none()] {
                    assert_noop!(AdminUtils::$call(origin, $max), DispatchError::BadOrigin);
                }
                for value in [Default::default(), $max] {
                    assert_ok!(AdminUtils::$call(RuntimeOrigin::root(), value));
                    assert_eq!($storage::<Test>::get(), value);
                }
            }};
        }
        check!(sudo_set_emission_bar_rank, EmissionBarRank, u16::MAX);
        check!(
            sudo_set_emission_bar_quantile,
            EmissionBarQuantile,
            U64F64::max_value()
        );
        check!(
            sudo_set_emission_gate_exponent,
            EmissionGateExponent,
            U64F64::max_value()
        );
        check!(
            sudo_set_tao_flow_normalization_exponent,
            FlowNormExponent,
            U64F64::max_value()
        );
    });
}
