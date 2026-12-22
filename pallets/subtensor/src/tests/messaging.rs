#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing
)]
use super::leasing::{setup_crowdloan, setup_leased_network};
use super::mock::*;
use crate::utils::messaging::{MessagingChannel, MessagingSpaceConfig, PostRule};
use crate::*;
use frame_support::{BoundedVec, assert_noop, assert_ok};
use frame_system::pallet_prelude::BlockNumberFor;
use sp_core::{H256, U256, hashing::blake2_256};
use sp_runtime::Percent;
use substrate_fixed::types::I96F32;

const TAO: u64 = 1_000_000_000;

fn channel(id: u16, name: &[u8], post: PostRule) -> MessagingChannel {
    MessagingChannel {
        id,
        name: BoundedVec::truncate_from(name.to_vec()),
        post,
    }
}

#[test]
fn coldkey_swap_rewrites_and_deduplicates_moderators() {
    new_test_ext(1).execute_with(|| {
        let (old, new, other) = (U256::from(1), U256::from(2), U256::from(3));
        let netuid = add_dynamic_network(&U256::from(10), &other);
        assert_ok!(SubtensorModule::set_messaging_space(
            RuntimeOrigin::signed(other),
            Some(netuid),
            MessagingSpaceConfig {
                channels: BoundedVec::truncate_from(vec![channel(0, b"general", PostRule::Staked)]),
                moderators: BoundedVec::truncate_from(vec![old]),
            }
        ));
        assert_ok!(SubtensorModule::set_messaging_space(
            RuntimeOrigin::root(),
            None,
            MessagingSpaceConfig {
                channels: BoundedVec::truncate_from(vec![channel(0, b"general", PostRule::Staked)]),
                moderators: BoundedVec::truncate_from(vec![old, new]),
            }
        ));

        assert_ok!(SubtensorModule::do_swap_coldkey(&old, &new));
        assert_eq!(
            MessagingSpaces::<Test>::get(Some(netuid))
                .unwrap()
                .moderators
                .into_inner(),
            vec![new]
        );
        assert_eq!(
            MessagingSpaces::<Test>::get(None::<NetUid>)
                .unwrap()
                .moderators
                .into_inner(),
            vec![new]
        );
    });
}

#[test]
fn full_hotkey_swap_rewrites_moderators() {
    new_test_ext(1).execute_with(|| {
        let (cold, old_hk, new_hk, owner) =
            (U256::from(1), U256::from(2), U256::from(3), U256::from(4));
        let netuid = add_dynamic_network(&U256::from(10), &owner);
        register_ok_neuron(netuid, old_hk, cold, 0);
        add_balance_to_coldkey_account(&cold, (10 * TAO).into());

        assert_ok!(SubtensorModule::set_messaging_space(
            RuntimeOrigin::signed(owner),
            Some(netuid),
            MessagingSpaceConfig {
                channels: BoundedVec::truncate_from(vec![channel(0, b"general", PostRule::Staked)]),
                moderators: BoundedVec::truncate_from(vec![old_hk]),
            }
        ));

        assert_ok!(SubtensorModule::do_swap_hotkey(
            RuntimeOrigin::signed(cold),
            &old_hk,
            &new_hk,
            None,
            false,
        ));
        assert_eq!(
            MessagingSpaces::<Test>::get(Some(netuid))
                .unwrap()
                .moderators
                .into_inner(),
            vec![new_hk]
        );
    });
}

#[test]
fn set_messaging_space_validation_and_dissolution() {
    new_test_ext(0).execute_with(|| {
        let (owner, stranger) = (U256::from(2), U256::from(9));
        let netuid = add_dynamic_network(&U256::from(1), &owner);
        let valid = MessagingSpaceConfig {
            channels: BoundedVec::truncate_from(vec![
                channel(0, b"general", PostRule::Staked),
                channel(1, b"announce", PostRule::Moderators),
            ]),
            moderators: BoundedVec::truncate_from(vec![stranger]),
        };

        // Non-owner rejected; non-root rejected for General; root netuid rejected.
        assert_noop!(
            SubtensorModule::set_messaging_space(
                RuntimeOrigin::signed(stranger),
                Some(netuid),
                valid.clone()
            ),
            Error::<Test>::NotSubnetOwner
        );
        assert!(
            SubtensorModule::set_messaging_space(RuntimeOrigin::signed(owner), None, valid.clone())
                .is_err()
        );
        assert_noop!(
            SubtensorModule::set_messaging_space(
                RuntimeOrigin::signed(owner),
                Some(NetUid::ROOT),
                valid.clone()
            ),
            Error::<Test>::SubnetNotExists
        );

        // Invalid configs rejected: empty channels, unsorted IDs, control chars, duplicate mods.
        for bad in [
            MessagingSpaceConfig {
                channels: BoundedVec::default(),
                moderators: BoundedVec::default(),
            },
            MessagingSpaceConfig {
                channels: BoundedVec::truncate_from(vec![
                    channel(2, b"a", PostRule::Staked),
                    channel(2, b"b", PostRule::Staked),
                ]),
                moderators: BoundedVec::default(),
            },
            MessagingSpaceConfig {
                channels: BoundedVec::truncate_from(vec![channel(
                    0,
                    b"bad\nname",
                    PostRule::Staked,
                )]),
                moderators: BoundedVec::default(),
            },
            MessagingSpaceConfig {
                channels: BoundedVec::truncate_from(vec![channel(0, b"ok", PostRule::Staked)]),
                moderators: BoundedVec::truncate_from(vec![stranger, stranger]),
            },
        ] {
            assert_noop!(
                SubtensorModule::set_messaging_space(
                    RuntimeOrigin::signed(owner),
                    Some(netuid),
                    bad
                ),
                Error::<Test>::InvalidMessagingSpace
            );
        }

        assert_ok!(SubtensorModule::set_messaging_space(
            RuntimeOrigin::signed(owner),
            Some(netuid),
            valid
        ));
        assert!(MessagingSpaces::<Test>::contains_key(Some(netuid)));

        // Dissolving removes the space config and re-registering changes the space ID.
        let before = SubtensorModule::messaging_space_id(Some(netuid));
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert!(!MessagingSpaces::<Test>::contains_key(Some(netuid)));
        while !DissolveCleanupQueue::<Test>::get().is_empty()
            || CurrentDissolveCleanupStatus::<Test>::get().is_some()
        {
            run_block_idle();
        }
        assert_eq!(add_dynamic_network(&U256::from(3), &U256::from(4)), netuid);
        assert_ne!(SubtensorModule::messaging_space_id(Some(netuid)), before);
    });
}

#[test]
fn messaging_owner_of_plain_and_leased_subnets() {
    new_test_ext(1).execute_with(|| {
        let owner = U256::from(10);
        let netuid = add_dynamic_network(&U256::from(11), &owner);
        assert_eq!(SubtensorModule::messaging_owner(netuid), owner);

        let beneficiary = U256::from(1);
        let end_block = 500;
        setup_crowdloan(
            0,
            10_000_000_000,
            1_000_000_000_000,
            beneficiary,
            &[(U256::from(2), 990_000_000_000)],
        );
        let (lease_id, lease) = setup_leased_network(
            beneficiary,
            Percent::from_percent(30),
            Some(end_block),
            Some(100_000_000_000),
        );
        assert_eq!(SubnetOwner::<Test>::get(lease.netuid), lease.coldkey);
        assert_eq!(SubtensorModule::messaging_owner(lease.netuid), beneficiary);

        run_to_block(end_block);
        let hotkey = U256::from(3);
        let _ = SubtensorModule::create_account_if_non_existent(&beneficiary, &hotkey);
        assert_ok!(SubtensorModule::terminate_lease(
            RuntimeOrigin::signed(beneficiary),
            lease_id,
            hotkey,
        ));
        assert!(!SubnetUidToLeaseId::<Test>::contains_key(lease.netuid));
        assert_eq!(SubtensorModule::messaging_owner(lease.netuid), beneficiary);
    });
}

#[test]
fn messaging_auth_and_units_enforce_post_rules_and_stake_scaling() {
    new_test_ext(1).execute_with(|| {
        add_network(NetUid::ROOT, 1, 0);
        let (owner_hot, owner, moderator) = (U256::from(1), U256::from(2), U256::from(11));
        let netuid = add_dynamic_network(&owner_hot, &owner);
        SubnetMovingPrice::<Test>::insert(netuid, I96F32::from_num(0.5));

        assert_ok!(SubtensorModule::set_messaging_space(
            RuntimeOrigin::signed(owner),
            Some(netuid),
            MessagingSpaceConfig {
                channels: BoundedVec::truncate_from(vec![
                    channel(0, b"general", PostRule::Staked),
                    channel(1, b"whales", PostRule::MinStake((5 * TAO).into())),
                    channel(2, b"neurons", PostRule::Neurons),
                    channel(3, b"validators", PostRule::Validators),
                    channel(4, b"announce", PostRule::Moderators),
                ]),
                moderators: BoundedVec::truncate_from(vec![moderator]),
            }
        ));

        let (staker, whale, neuron, neuron_cold, outsider) = (
            U256::from(3),
            U256::from(4),
            U256::from(5),
            U256::from(6),
            U256::from(7),
        );
        register_ok_neuron(netuid, neuron, neuron_cold, 0);
        let uid = Uids::<Test>::get(netuid, neuron).unwrap();
        let mut permits = ValidatorPermit::<Test>::get(netuid);
        if permits.len() <= uid as usize {
            permits.resize(uid as usize + 1, false);
        }
        permits[uid as usize] = true;
        ValidatorPermit::<Test>::insert(netuid, permits);

        // At price 0.5: 2 alpha = 1 TAO -> 10 units; 20 alpha = 10 TAO -> 100 units.
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &owner_hot,
            &staker,
            netuid,
            (2 * TAO).into(),
        );
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &owner_hot,
            &whale,
            netuid,
            (20 * TAO).into(),
        );
        // Owner coldkey stakes 4 alpha (2 TAO) on `neuron` hotkey -> counts for `neuron` too!
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &neuron,
            &neuron_cold,
            netuid,
            (4 * TAO).into(),
        );
        // Root stake counts for General and Private.
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &owner_hot,
            &outsider,
            NetUid::ROOT,
            (3 * TAO).into(),
        );

        assert_eq!(SubtensorModule::messaging_budget(&U256::from(99)), 0);
        // Unstaked moderator gets no free storage quota (moderation actions use SPACE_MOD_BUDGET).
        assert_eq!(SubtensorModule::messaging_budget(&moderator), 0);

        // Channel 0 (Staked): staker, whale, neuron, mod allowed; outsider (root-only stake) denied on subnet.
        assert!(SubtensorModule::messaging_can_post(
            &staker,
            Some(netuid),
            0,
        ));
        assert!(!SubtensorModule::messaging_can_post(
            &outsider,
            Some(netuid),
            0,
        ));
        // Outsider CAN post in General thanks to root stake.
        assert!(SubtensorModule::messaging_can_post(&outsider, None, 0));

        // Channel 1 (MinStake 5 TAO): whale (10 TAO) & mod pass; staker (1 TAO) fails.
        assert!(SubtensorModule::messaging_can_post(&whale, Some(netuid), 1,));
        assert!(!SubtensorModule::messaging_can_post(
            &staker,
            Some(netuid),
            1,
        ));

        // Channel 2 (Neurons) & 3 (Validators): neuron passes, whale fails, moderator passes all.
        assert!(SubtensorModule::messaging_can_post(
            &neuron,
            Some(netuid),
            2,
        ));
        assert!(SubtensorModule::messaging_can_post(
            &neuron,
            Some(netuid),
            3,
        ));
        assert!(!SubtensorModule::messaging_can_post(
            &whale,
            Some(netuid),
            2,
        ));
        assert!(!SubtensorModule::messaging_can_post(
            &whale,
            Some(netuid),
            3,
        ));

        // Channel 4 (Moderators): moderator passes; others fail.
        assert!(SubtensorModule::messaging_can_post(
            &moderator,
            Some(netuid),
            4,
        ));
        assert!(!SubtensorModule::messaging_can_post(
            &whale,
            Some(netuid),
            4,
        ));

        // Budgets (256 KiB / TAO with 256 KiB floor at >= 0.1 TAO, 1 MiB neuron floor, 0 unstaked).
        assert_eq!(
            SubtensorModule::messaging_budget(&staker),
            MESSAGING_BUDGET_PER_TAO
        );
        assert_eq!(
            SubtensorModule::messaging_budget(&whale),
            10 * MESSAGING_BUDGET_PER_TAO
        );
        assert_eq!(
            SubtensorModule::messaging_budget(&outsider),
            3 * MESSAGING_BUDGET_PER_TAO
        );
        assert_eq!(
            SubtensorModule::messaging_budget(&neuron),
            MESSAGING_BUDGET_NEURON
        );
        // Small staker (0.1 TAO = 0.2 alpha at price 0.5) hits the 256 KiB stake floor.
        let small = U256::from(88);
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &owner_hot,
            &small,
            netuid,
            (TAO / 5).into(),
        );
        assert_eq!(
            SubtensorModule::messaging_budget(&small),
            MESSAGING_BUDGET_FLOOR
        );
    });
}

#[test]
fn messaging_spaces_lists_general_then_subnets_with_channels() {
    new_test_ext(1).execute_with(|| {
        add_network(NetUid::ROOT, 1, 0);
        let owner = U256::from(2);
        let netuid = add_dynamic_network(&U256::from(1), &owner);
        let [general, space] = <[_; 2]>::try_from(SubtensorModule::messaging_spaces()).unwrap();
        assert_eq!(
            (
                general.netuid,
                general.id,
                general.owner,
                general.channels.len()
            ),
            (None, SubtensorModule::messaging_space_id(None), None, 1)
        );
        assert_eq!(
            (space.netuid, space.id, space.owner, space.channels.len()),
            (
                Some(netuid),
                SubtensorModule::messaging_space_id(Some(netuid)),
                Some(owner),
                1
            )
        );

        let genesis = System::block_hash(BlockNumberFor::<Test>::zero());
        let hash =
            |label: &[u8], tail: &[u8]| H256(blake2_256(&[label, genesis.as_ref(), tail].concat()));
        let counter = RegisteredSubnetCounter::<Test>::get(netuid).to_le_bytes();
        let subnet = [u16::from(netuid).to_le_bytes().as_slice(), &counter].concat();
        assert_eq!(general.id, hash(b"samp/space", &[]));
        assert_eq!(space.id, hash(b"samp/space", &subnet));
    });
}
