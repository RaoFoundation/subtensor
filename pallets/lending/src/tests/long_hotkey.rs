//! The hotkey of a long, of either kind (`SPEC-longs.md` section 12): where the collateral
//! goes back when the long ends, and the holder's list of staking hotkeys while it is open.
//!
//! * The collateral goes back to a stake the holder can unstake. If the hotkey of the open
//!   cannot take it, it goes to the owner hotkey of the subnet. If that hotkey cannot take
//!   it either, the long is not ended (audit finding L1).
//! * The hotkey of an open long stays on the holder's list of staking hotkeys, and leaves
//!   it when the long has ended and no stake is left (audit finding L2).

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use frame_support::{
    assert_err_ignore_postinfo, assert_noop, assert_ok, traits::Hooks, weights::Weight,
};
use pallet_subtensor::{
    ColdkeySwapReannouncementDelay, CurrentDissolveCleanupStatus, Error as SubtensorError,
    MAX_STAKING_HOTKEYS, Owner, StakingHotkeys, SubnetOwnerHotkey,
    subnets::dissolution::DissolveCleanupPhase,
};
use sp_core::U256;
use subtensor_runtime_common::{AlphaBalance, NetUid, Token};

use super::{mock::*, setup::*};
use crate::{
    Event, LongParamsStore, LongPositions,
    params::LongParams,
    types::{LongPosition, Side},
};

/// The two kinds of long. Every rule of this file is the same for both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Borrow,
    Buying,
}

const KINDS: [Kind; 2] = [Kind::Borrow, Kind::Buying];

impl Kind {
    fn side(self) -> Side {
        match self {
            Kind::Borrow => Side::Long,
            Kind::Buying => Side::BuyLong,
        }
    }

    fn open(self, who: U256, netuid: NetUid, hotkey: U256) {
        ensure_block_began(netuid);
        let origin = RuntimeOrigin::signed(who);
        let opened = match self {
            Kind::Borrow => Lending::open_long(origin, netuid, LIFT, LONG_COLLATERAL, hotkey),
            Kind::Buying => {
                Lending::open_buy_long(origin, netuid, LIFT, LONG_COLLATERAL, hotkey, 0)
            }
        };
        assert_ok!(opened);
    }

    fn close(self, who: U256, netuid: NetUid) -> frame_support::dispatch::DispatchResult {
        let origin = RuntimeOrigin::signed(who);
        match self {
            Kind::Borrow => Lending::close_long(origin, netuid),
            Kind::Buying => Lending::close_buy_long(origin, netuid),
        }
    }

    fn position(self, who: U256, netuid: NetUid) -> Option<LongPosition<U256, u64>> {
        match self {
            Kind::Borrow => LongPositions::<Test>::get(netuid, who),
            Kind::Buying => buy_long(who, netuid),
        }
    }
}

/// The hotkey of a validator that is not the owner hotkey of the subnet.
fn validator() -> U256 {
    U256::from(7_001)
}

fn validator_coldkey() -> U256 {
    U256::from(7_002)
}

/// The hotkey the validator swaps to.
fn new_validator() -> U256 {
    U256::from(7_003)
}

/// The holder of the audit's cases: all of its stake is with the validator.
fn hank() -> U256 {
    U256::from(7_010)
}

/// An account that announces a coldkey swap.
fn announcer() -> U256 {
    U256::from(7_020)
}

/// An account that has opted out of new staking hotkeys.
fn victim() -> U256 {
    U256::from(7_030)
}

fn owner_hotkey(netuid: NetUid) -> U256 {
    SubnetOwnerHotkey::<Test>::try_get(netuid).expect("the subnet stores its owner hotkey")
}

fn listed(who: U256, hotkey: U256) -> bool {
    StakingHotkeys::<Test>::get(who).contains(&hotkey)
}

/// A subnet with every kind of position on, and Hank with exactly the collateral of one
/// long staked on the validator's hotkey, and with TAO to repay a borrow.
fn subnet_with_hank() -> NetUid {
    let netuid = buy_long_subnet();
    assert_ok!(SubtensorModule::create_account_if_non_existent(
        &validator_coldkey(),
        &validator()
    ));
    fund(&hank(), START_BALANCE);
    give_stake(hank(), validator(), netuid, LONG_COLLATERAL);
    assert!(listed(hank(), validator()));
    netuid
}

/// The validator swaps its hotkey on every subnet: the old hotkey is no hotkey account
/// any more.
fn retire_validator_hotkey() {
    assert_ok!(SubtensorModule::perform_hotkey_swap_on_all_subnets(
        &validator(),
        &new_validator(),
        &validator_coldkey(),
        &mut Weight::zero(),
        false,
    ));
    assert!(!SubtensorModule::hotkey_account_exists(&validator()));
}

/// A coldkey swap is announced to `address`: for as long as the announcement lives, the
/// address cannot become a hotkey account, of Hank or of anyone.
///
/// The announcement was made before PR #3397 closed `announce_coldkey_swap_v2`: it is
/// written to storage as that call stored it. Changed with approval by Jacob 2026-12-09
/// 19:25 UTC.
fn reserve_as_coldkey_swap_destination(address: U256) {
    // The reservation lives as long as its announcement may be carried out. The tests run
    // past the short delay of the test chain, so the delay is made long.
    ColdkeySwapReannouncementDelay::<Test>::put(1_000_000);
    restore_v2_coldkey_swap_announcement(announcer(), address);
    assert_noop!(
        SubtensorModule::create_account_if_non_existent(&hank(), &address),
        SubtensorError::<Test>::ColdkeySwapDestinationReserved
    );
}

/// Hank unstakes `alpha` from `hotkey` and gets TAO for it: the stake is one he can use.
fn assert_can_unstake(netuid: NetUid, hotkey: U256, alpha: u64) {
    let held = balance(&hank());
    let staked = stake_on(hank(), hotkey, netuid);
    assert_ok!(SubtensorModule::remove_stake(
        RuntimeOrigin::signed(hank()),
        hotkey,
        netuid,
        AlphaBalance::from(alpha),
    ));
    assert_eq!(stake_on(hank(), hotkey, netuid), staked - alpha);
    assert!(balance(&hank()) > held);
}

fn returned_to_owner_hotkey() -> Vec<(U256, U256, U256, u64)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::CollateralReturnedToOwnerHotkey {
                who,
                hotkey,
                owner_hotkey,
                alpha,
                ..
            } => Some((who, hotkey, owner_hotkey, alpha)),
            _ => None,
        })
        .collect()
}

fn refused_returns() -> Vec<(U256, U256)> {
    lending_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::CollateralReturnRefused { who, hotkey, .. } => Some((who, hotkey)),
            _ => None,
        })
        .collect()
}

fn set_long_params(change: impl FnOnce(&mut LongParams)) {
    let mut params = LongParamsStore::<Test>::get();
    change(&mut params);
    assert_ok!(Lending::set_long_params(RuntimeOrigin::root(), params));
}

#[test]
fn a_hotkey_swap_keeps_an_open_buy_longs_conviction_lock_with_its_position() {
    new_test_ext().execute_with(|| {
        let netuid = subnet_with_hank();
        assert_ok!(SubtensorModule::do_lock_stake(
            &hank(),
            netuid,
            &validator(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        Kind::Buying.open(hank(), netuid, validator());
        let (_, old_lock) = crate::BuyLongLockedCollateral::<Test>::get(netuid, hank())
            .expect("the buy-long has the source lock");
        assert_eq!(old_lock.locked_mass.to_u64(), LONG_COLLATERAL);

        retire_validator_hotkey();

        let pos = Kind::Buying.position(hank(), netuid).unwrap();
        assert_eq!(pos.hotkey, new_validator());
        let (_, new_lock) = crate::BuyLongLockedCollateral::<Test>::get(netuid, hank())
            .expect("the hotkey swap moved the conviction lock");
        assert!(pallet_subtensor::Lock::<Test>::get((hank(), netuid, validator())).is_none());
        assert_invariants();
        run_lending_to(1_801);
        assert!(
            long_charges()
                .iter()
                .any(|(who, _, sold, _)| *who == hank() && *sold > 0)
        );
        let (_, remaining) = crate::BuyLongLockedCollateral::<Test>::get(netuid, hank())
            .expect("interest leaves the surviving conviction lock on the new hotkey");
        assert!(remaining.locked_mass < new_lock.locked_mass);
        assert_invariants();
        assert_ok!(Kind::Buying.close(hank(), netuid));
        assert!(pallet_subtensor::Lock::<Test>::get((hank(), netuid, new_validator())).is_some());
        assert_invariants();
    });
}

#[test]
fn a_locked_buy_long_return_to_the_owner_hotkey_preserves_its_lock() {
    new_test_ext().execute_with(|| {
        let netuid = subnet_with_hank();
        let owner = owner_hotkey(netuid);
        assert_ok!(SubtensorModule::do_lock_stake(
            &hank(),
            netuid,
            &validator(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        Kind::Buying.open(hank(), netuid, validator());
        Owner::<Test>::remove(validator());
        reserve_as_coldkey_swap_destination(validator());
        // Raise pool price so voluntary close does not burn locked collateral.
        let alpha = pool_alpha(netuid);
        pallet_subtensor::SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha / 2));

        assert_ok!(Kind::Buying.close(hank(), netuid));
        let lock = pallet_subtensor::Lock::<Test>::get((hank(), netuid, owner))
            .expect("fallback return moves the surviving conviction lock to taken_by");
        assert_eq!(lock.locked_mass, AlphaBalance::from(LONG_COLLATERAL));
        assert!(pallet_subtensor::Lock::<Test>::get((hank(), netuid, validator())).is_none());
        assert!(pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, owner).is_some());
        assert!(pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, validator()).is_none());
        assert!(crate::BuyLongLockedCollateral::<Test>::get(netuid, hank()).is_none());
        assert_invariants();
    });
}

// Audit finding L1 (retired hotkey plus reservation). A hotkey swap retires the hotkey of
// an open long, and a coldkey-swap announcement then reserves its address, so it cannot
// become the holder's hotkey again. The collateral of the closed long must not land on
// that address: stake there cannot be unstaked or moved (`HotKeyAccountNotExists`). It
// goes to the owner hotkey of the subnet, and the holder can unstake it.
// Shared helper `reserve_as_coldkey_swap_destination` changed after PR #3397:
// approved by Jacob 2026-12-09 19:25 UTC.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn collateral_of_a_closed_long_on_a_retired_and_reserved_hotkey_can_be_unstaked() {
    for kind in KINDS {
        new_test_ext().execute_with(|| {
            let netuid = subnet_with_hank();
            let owner = owner_hotkey(netuid);
            assert_ne!(owner, validator());
            kind.open(hank(), netuid, validator());
            assert_eq!(stake_on(hank(), validator(), netuid), 0);
            assert_eq!(stake_on(hank(), owner, netuid), 0);

            retire_validator_hotkey();
            reserve_as_coldkey_swap_destination(validator());
            System::reset_events();

            assert_ok!(kind.close(hank(), netuid));

            assert!(kind.position(hank(), netuid).is_none());
            // Nothing is on the retired address, where no call could take it out.
            assert_eq!(stake_on(hank(), validator(), netuid), 0);
            assert!(!SubtensorModule::hotkey_account_exists(&validator()));
            // All that the close returns is on the owner hotkey, under Hank's coldkey.
            let returned = stake_on(hank(), owner, netuid);
            assert!(returned > 0);
            if kind == Kind::Borrow {
                assert_eq!(returned, LONG_COLLATERAL);
            }
            assert_eq!(
                returned_to_owner_hotkey(),
                vec![(hank(), validator(), owner, returned)]
            );
            // The long has ended and no stake is on its hotkey: the hotkey leaves the list.
            assert!(!listed(hank(), validator()));
            assert!(listed(hank(), owner));

            // The user-visible outcome: Hank unstakes all of it.
            assert_can_unstake(netuid, owner, returned);
            assert_invariants();
        });
    }
}

// Audit finding L1, at the end the chain makes: the expiry of the long refunds the
// collateral its default does not keep. With the hotkey retired and reserved, the refund
// goes to the owner hotkey of the subnet, and the holder can unstake it.
// Shared helper `reserve_as_coldkey_swap_destination` changed after PR #3397:
// approved by Jacob 2026-12-09 19:25 UTC.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn collateral_of_an_expired_long_on_a_retired_and_reserved_hotkey_can_be_unstaked() {
    for kind in KINDS {
        new_test_ext().execute_with(|| {
            let netuid = subnet_with_hank();
            let owner = owner_hotkey(netuid);
            set_long_params(|params| params.max_long_duration_blocks = 7_200);
            kind.open(hank(), netuid, validator());
            let opened = kind.position(hank(), netuid).unwrap();
            let expiry = Lending::long_expires_at(opened.opened_at);

            retire_validator_hotkey();
            reserve_as_coldkey_swap_destination(validator());
            run_lending_to(expiry - 1);
            assert!(kind.position(hank(), netuid).is_some());
            System::reset_events();
            run_lending_to(expiry);

            assert!(kind.position(hank(), netuid).is_none());
            assert!(refused_returns().is_empty());
            assert_eq!(stake_on(hank(), validator(), netuid), 0);
            let returned = stake_on(hank(), owner, netuid);
            assert!(returned > 0);
            assert_eq!(
                returned_to_owner_hotkey(),
                vec![(hank(), validator(), owner, returned)]
            );
            assert!(!listed(hank(), validator()));

            assert_can_unstake(netuid, owner, returned);
            assert_invariants();
        });
    }
}

/// A retired hotkey that nothing reserves becomes the holder's hotkey again, and takes the
/// collateral: the owner hotkey is for a hotkey that cannot.
#[test]
fn a_retired_hotkey_that_can_be_the_holders_again_takes_the_collateral() {
    for kind in KINDS {
        new_test_ext().execute_with(|| {
            let netuid = subnet_with_hank();
            let owner = owner_hotkey(netuid);
            kind.open(hank(), netuid, validator());
            retire_validator_hotkey();
            System::reset_events();

            assert_ok!(kind.close(hank(), netuid));

            let returned = stake_on(hank(), validator(), netuid);
            assert!(returned > 0);
            assert_eq!(stake_on(hank(), owner, netuid), 0);
            assert!(returned_to_owner_hotkey().is_empty());
            assert_eq!(Owner::<Test>::get(validator()), hank());
            assert!(listed(hank(), validator()));
            assert_can_unstake(netuid, validator(), returned);
            assert_invariants();
        });
    }
}

/// The owner hotkey of the subnet cannot take the collateral either: the subnet stores no
/// owner hotkey, or the one it stores is no hotkey account. The long is not ended. A close
/// is refused and changes nothing. An expiry is refused: the long stays open, and the
/// chain ends it at a later scheduled charge, once a hotkey can take the collateral.
#[test]
fn a_long_is_not_ended_while_no_hotkey_can_take_its_collateral() {
    for kind in KINDS {
        for owner_row_missing in [false, true] {
            new_test_ext().execute_with(|| {
                let netuid = subnet_with_hank();
                let owner = owner_hotkey(netuid);
                let owner_coldkey = Owner::<Test>::get(owner);
                // The value a read of a missing entry gives: a placeholder account.
                let placeholder = {
                    let stored = SubnetOwnerHotkey::<Test>::take(netuid);
                    let placeholder = SubnetOwnerHotkey::<Test>::get(netuid);
                    SubnetOwnerHotkey::<Test>::insert(netuid, stored);
                    placeholder
                };
                set_long_params(|params| params.max_long_duration_blocks = 7_200);
                kind.open(hank(), netuid, validator());
                let opened = kind.position(hank(), netuid).unwrap();
                let expiry = Lending::long_expires_at(opened.opened_at);
                retire_validator_hotkey();
                reserve_as_coldkey_swap_destination(validator());
                if owner_row_missing {
                    Owner::<Test>::remove(owner);
                } else {
                    SubnetOwnerHotkey::<Test>::remove(netuid);
                }

                // The holder's close is refused, and nothing changes.
                assert_noop!(
                    kind.close(hank(), netuid),
                    SubtensorError::<Test>::HotKeyAccountNotExists
                );
                assert_eq!(kind.position(hank(), netuid), Some(opened.clone()));

                // For borrows, expiry is refused: the long stays open, out of the expiry
                // index, and ends at a later scheduled charge once a hotkey can take it.
                // For buying longs, expiry is unblockable and settles atomically.
                run_lending_to(expiry - 1);
                System::reset_events();
                run_lending_to(expiry);
                if kind == Kind::Buying {
                    assert!(refused_returns().is_empty());
                    assert!(kind.position(hank(), netuid).is_none());
                    for address in [validator(), owner, placeholder] {
                        assert_eq!(stake_on(hank(), address, netuid), 0);
                    }
                    assert!(!listed(hank(), validator()));
                    assert_invariants();
                    return;
                }
                assert_eq!(refused_returns(), vec![(hank(), validator())]);
                assert!(returned_to_owner_hotkey().is_empty());
                let open = kind.position(hank(), netuid).expect("the long stays open");
                assert!(open.collateral > 0);
                assert!(!Lending::end_is_scheduled(
                    kind.side(),
                    netuid,
                    &hank(),
                    open.opened_at
                ));
                // No alpha is on an address the holder cannot unstake from.
                for address in [validator(), owner, placeholder] {
                    assert_eq!(stake_on(hank(), address, netuid), 0);
                }
                assert!(listed(hank(), validator()));
                assert_invariants();

                // The owner hotkey is usable again. The next scheduled charge of the long
                // ends it, and the refund goes there.
                if owner_row_missing {
                    Owner::<Test>::insert(owner, owner_coldkey);
                } else {
                    SubnetOwnerHotkey::<Test>::insert(netuid, owner);
                }
                System::reset_events();
                run_lending_to(charge_block(kind.side(), hank(), netuid));

                assert!(kind.position(hank(), netuid).is_none());
                let returned = stake_on(hank(), owner, netuid);
                assert!(returned > 0);
                assert_eq!(
                    returned_to_owner_hotkey(),
                    vec![(hank(), validator(), owner, returned)]
                );
                assert_eq!(stake_on(hank(), validator(), netuid), 0);
                assert!(!listed(hank(), validator()));
                assert_can_unstake(netuid, owner, returned);
                assert_invariants();
            });
        }
    }
}

/// A holder that has opted out of new staking hotkeys does not get the owner hotkey on its
/// list by a return of collateral: the long is not ended. Once the holder allows new
/// staking hotkeys, the close goes through.
#[test]
fn the_owner_hotkey_is_not_put_on_the_list_of_a_holder_that_opted_out() {
    for kind in KINDS {
        new_test_ext().execute_with(|| {
            let netuid = subnet_with_hank();
            let owner = owner_hotkey(netuid);
            kind.open(hank(), netuid, validator());
            retire_validator_hotkey();
            reserve_as_coldkey_swap_destination(validator());
            assert_ok!(SubtensorModule::set_reject_staking_hotkey_growth(
                RuntimeOrigin::signed(hank()),
                true,
            ));

            assert_noop!(
                kind.close(hank(), netuid),
                SubtensorError::<Test>::HotKeyAccountNotExists
            );
            assert!(!listed(hank(), owner));

            assert_ok!(SubtensorModule::set_reject_staking_hotkey_growth(
                RuntimeOrigin::signed(hank()),
                false,
            ));
            assert_ok!(kind.close(hank(), netuid));
            let returned = stake_on(hank(), owner, netuid);
            assert!(returned > 0);
            assert_can_unstake(netuid, owner, returned);
            assert_invariants();
        });
    }
}

/// On the dissolve path lending settles every long before the cleanup removes the owner
/// hotkey of the subnet: at every step of the cleanup, a subnet that still has a long
/// still stores its owner hotkey.
#[test]
fn lending_settles_every_long_before_the_cleanup_removes_the_owner_hotkey() {
    new_test_ext().execute_with(|| {
        let netuid = subnet_with_hank();
        let owner = owner_hotkey(netuid);
        Kind::Borrow.open(hank(), netuid, validator());
        give_stake(alice(), validator(), netuid, LONG_COLLATERAL);
        Kind::Buying.open(alice(), netuid, validator());
        let has_longs = || {
            Kind::Borrow.position(hank(), netuid).is_some()
                || Kind::Buying.position(alice(), netuid).is_some()
        };
        let stores_owner_hotkey = || SubnetOwnerHotkey::<Test>::try_get(netuid) == Ok(owner);
        flag(netuid);
        assert!(has_longs() && stores_owner_hotkey());

        // Small idle steps, so that the cleanup stops between its phases.
        const STEP: u64 = 2_000_000_000;
        let mut steps = 0;
        while has_longs() {
            SubtensorModule::on_idle(System::block_number(), Weight::from_parts(STEP, u64::MAX));
            System::set_block_number(System::block_number() + 1);
            steps += 1;
            assert!(steps < 64, "the settlement of the longs stalled");
            // A long is never left on a subnet that lost its owner hotkey.
            assert!(stores_owner_hotkey());
        }

        // The longs are settled in the phase that counts the subnet's alpha. The cleanup
        // is now at the staker walk, and the subnet still stores its owner hotkey.
        assert_eq!(
            CurrentDissolveCleanupStatus::<Test>::get().map(|status| status.phase),
            Some(DissolveCleanupPhase::AlphaInOutStakesSettleStakes)
        );
        assert!(stores_owner_hotkey());
        assert!(Kind::Borrow.position(hank(), netuid).is_none());
        assert!(Kind::Buying.position(alice(), netuid).is_none());

        // The cleanup removes the owner hotkey in a later phase, and lending has no
        // record left.
        dissolve_rest(netuid);
        assert!(!cleanup_pending(netuid));
        assert!(SubnetOwnerHotkey::<Test>::try_get(netuid).is_err());
        assert!(!has_lending_records(netuid));
        // A dissolution pays a long in TAO: no alpha went back to a hotkey.
        assert!(returned_to_owner_hotkey().is_empty());
    });
}

// Audit finding L2. A long that takes all the stake on its hotkey must keep the hotkey on
// the holder's list of staking hotkeys. With the hotkey off the list, a coldkey swap into
// an account that has opted out of new staking hotkeys passed that account's check, and
// the hotkey landed on its list when the long ended. The swap is refused.
#[test]
fn regression_a_coldkey_swap_into_an_opted_out_account_is_refused_while_a_long_uses_a_hotkey() {
    for kind in KINDS {
        new_test_ext().execute_with(|| {
            let netuid = subnet_with_hank();
            assert_ok!(SubtensorModule::set_reject_staking_hotkey_growth(
                RuntimeOrigin::signed(victim()),
                true,
            ));
            kind.open(hank(), netuid, validator());
            // All of Hank's stake on the hotkey is in the long. The hotkey stays listed.
            assert_eq!(stake_on(hank(), validator(), netuid), 0);
            assert_eq!(StakingHotkeys::<Test>::get(hank()), vec![validator()]);
            let opened = kind.position(hank(), netuid).unwrap();

            let state = sp_io::storage::root(sp_runtime::StateVersion::V1);
            assert_err_ignore_postinfo!(
                SubtensorModule::swap_coldkey(RuntimeOrigin::signed(hank()), victim()),
                SubtensorError::<Test>::AccountRejectsStakingHotkeyGrowth
            );
            // The refused swap changed nothing.
            assert_eq!(sp_io::storage::root(sp_runtime::StateVersion::V1), state);

            // The long is Hank's, and the victim's list is as it was.
            assert_eq!(kind.position(hank(), netuid), Some(opened));
            assert!(kind.position(victim(), netuid).is_none());
            assert!(StakingHotkeys::<Test>::get(victim()).is_empty());

            // The long ends for Hank, on his hotkey. The victim's list stays empty.
            assert_ok!(kind.close(hank(), netuid));
            assert!(stake_on(hank(), validator(), netuid) > 0);
            assert!(StakingHotkeys::<Test>::get(victim()).is_empty());
            assert_invariants();
        });
    }
}

/// A coldkey swap into an account that takes new staking hotkeys moves the long and the
/// hotkey it uses together, and the long then ends on the new coldkey's list.
#[test]
fn a_coldkey_swap_moves_the_long_and_the_hotkey_it_uses_together() {
    for kind in KINDS {
        new_test_ext().execute_with(|| {
            let netuid = subnet_with_hank();
            let fresh = U256::from(7_040);
            kind.open(hank(), netuid, validator());

            assert_ok!(SubtensorModule::swap_coldkey(
                RuntimeOrigin::signed(hank()),
                fresh,
            ));

            assert!(kind.position(hank(), netuid).is_none());
            assert!(kind.position(fresh, netuid).is_some());
            assert!(!listed(hank(), validator()));
            assert!(listed(fresh, validator()));

            assert_ok!(kind.close(fresh, netuid));
            assert!(stake_on(fresh, validator(), netuid) > 0);
            assert_eq!(stake_on(hank(), validator(), netuid), 0);
            assert!(listed(fresh, validator()));
            assert_invariants();
        });
    }
}

/// The hotkey of an open long stays on the holder's list with no stake on it, also when
/// the validator swaps the hotkey. It leaves the list when the long ends and returns
/// nothing.
#[test]
fn the_hotkey_of_a_long_leaves_the_list_when_the_long_ends_with_no_stake() {
    for kind in KINDS {
        new_test_ext().execute_with(|| {
            let netuid = subnet_with_hank();
            set_long_params(|params| params.max_long_duration_blocks = 7_200);
            kind.open(hank(), netuid, validator());
            let opened = kind.position(hank(), netuid).unwrap();
            assert_eq!(stake_on(hank(), validator(), netuid), 0);
            assert_eq!(StakingHotkeys::<Test>::get(hank()), vec![validator()]);

            // The long does not follow the hotkey swap of the validator.
            retire_validator_hotkey();
            assert_eq!(StakingHotkeys::<Test>::get(hank()), vec![validator()]);
            assert_eq!(kind.position(hank(), netuid).unwrap().hotkey, validator());

            // The price falls so far that the alpha of the long sells for less than its
            // lifted TAO: the default at the expiry keeps all of it and returns nothing.
            set_spot(netuid, 0.000_01);
            run_lending_to(Lending::long_expires_at(opened.opened_at));

            assert!(kind.position(hank(), netuid).is_none());
            assert_eq!(stake_on(hank(), validator(), netuid), 0);
            assert!(StakingHotkeys::<Test>::get(hank()).is_empty());
            assert_invariants();
        });
    }
}

/// A hotkey that another open long of the holder uses stays on the list when a long ends.
/// It leaves the list when the last long that uses it has ended.
#[test]
fn the_hotkey_stays_on_the_list_while_another_long_uses_it() {
    new_test_ext().execute_with(|| {
        let netuid = subnet_with_hank();
        give_stake(hank(), validator(), netuid, LONG_COLLATERAL);
        set_long_params(|params| params.max_long_duration_blocks = 7_200);
        Kind::Buying.open(hank(), netuid, validator());
        run_lending_to(11);
        Kind::Borrow.open(hank(), netuid, validator());
        assert_eq!(stake_on(hank(), validator(), netuid), 0);
        // The price falls so far that the alpha of each long sells for less than what the
        // long owes: each long defaults at its next scheduled charge, and returns nothing.
        set_spot(netuid, 0.000_01);
        let open = |kind: Kind| kind.position(hank(), netuid).is_some();

        // The long that was opened first ends first. The other is still open and uses
        // the hotkey: the hotkey stays on the list, with no stake on it.
        run_lending_to(charge_block(Side::BuyLong, hank(), netuid));
        assert!(!open(Kind::Buying) && open(Kind::Borrow));
        assert_eq!(stake_on(hank(), validator(), netuid), 0);
        assert!(listed(hank(), validator()));

        // The other long ends too: nothing uses the hotkey, and it leaves the list.
        run_lending_to(charge_block(Side::Long, hank(), netuid));
        assert!(!open(Kind::Borrow));
        assert_eq!(stake_on(hank(), validator(), netuid), 0);
        assert!(!listed(hank(), validator()));
        assert_invariants();
    });
}

/// The hotkey of an open long keeps its place under the limit of staking hotkeys: a
/// holder at the limit cannot take one more hotkey while the long is open, so the hotkey
/// can always take the collateral back.
#[test]
fn a_full_list_keeps_the_place_of_the_hotkey_of_an_open_long() {
    for kind in KINDS {
        new_test_ext().execute_with(|| {
            let netuid = subnet_with_hank();
            // Hank's list is full, with the validator's hotkey on it.
            let mut hotkeys = vec![validator()];
            hotkeys.extend((1..u64::from(MAX_STAKING_HOTKEYS)).map(|n| U256::from(8_000 + n)));
            StakingHotkeys::<Test>::insert(hank(), hotkeys);
            let another = U256::from(9_000);
            assert_noop!(
                SubtensorModule::ensure_staking_hotkeys_can_grow(&hank(), &another),
                SubtensorError::<Test>::TooManyStakingHotkeys
            );

            kind.open(hank(), netuid, validator());

            // The list is as long as it was: the hotkey of the long holds its place.
            assert_eq!(
                StakingHotkeys::<Test>::get(hank()).len(),
                MAX_STAKING_HOTKEYS as usize
            );
            assert!(listed(hank(), validator()));
            assert_noop!(
                SubtensorModule::ensure_staking_hotkeys_can_grow(&hank(), &another),
                SubtensorError::<Test>::TooManyStakingHotkeys
            );

            // The collateral goes back to the hotkey of the open.
            System::reset_events();
            assert_ok!(kind.close(hank(), netuid));
            assert!(stake_on(hank(), validator(), netuid) > 0);
            assert!(returned_to_owner_hotkey().is_empty());
            assert_eq!(
                StakingHotkeys::<Test>::get(hank()).len(),
                MAX_STAKING_HOTKEYS as usize
            );
        });
    }
}

#[test]
fn audit_fix_9_retained_buy_long_stakers_stay_on_old_hotkey_and_cap_enforced() {
    new_test_ext().execute_with(|| {
        let netuid = subnet_with_hank();
        // Part A: retained buy-long-only staker (hank) and combined staker (bob) stay on validator()
        // when swap_hotkey_locks_on_subnet_except retains them.
        assert_ok!(SubtensorModule::do_lock_stake(
            &hank(),
            netuid,
            &validator(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        Kind::Buying.open(hank(), netuid, validator());

        // Non-retained staker (alice) moves to new_validator().
        give_stake(alice(), validator(), netuid, LONG_COLLATERAL);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &validator(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        Kind::Buying.open(alice(), netuid, validator());

        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &bob(),
            &new_validator()
        ));
        let mut retained = alloc::collections::BTreeSet::new();
        retained.insert(hank());
        SubtensorModule::swap_hotkey_locks_on_subnet_except(
            &validator(),
            &new_validator(),
            netuid,
            &retained,
        );

        // hank (retained) stayed on validator(); alice (non-retained) moved to new_validator().
        assert_eq!(
            crate::BuyLongPositions::<Test>::get(netuid, hank())
                .unwrap()
                .hotkey,
            validator()
        );
        assert_eq!(
            crate::BuyLongPositions::<Test>::get(netuid, alice())
                .unwrap()
                .hotkey,
            new_validator()
        );
        assert_eq!(
            pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, validator())
                .unwrap()
                .locked_mass,
            AlphaBalance::from(LONG_COLLATERAL)
        );
        assert_eq!(
            pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, new_validator())
                .unwrap()
                .locked_mass,
            AlphaBalance::from(LONG_COLLATERAL)
        );
        assert_invariants();

        // Part B: lending_return_stake_for enforces MAX_STAKING_HOTKEYS (256) even when the
        // target hotkey already exists as a hotkey account.
        let full_ck = U256::from(88_001);
        let extra_hk = U256::from(88_002);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &bob(),
            &extra_hk
        ));
        let mut list = Vec::new();
        for i in 0..MAX_STAKING_HOTKEYS {
            list.push(U256::from(90_000 + u64::from(i)));
        }
        StakingHotkeys::<Test>::insert(full_ck, list);
        assert_noop!(
            SubtensorModule::lending_return_stake_for(
                netuid,
                &full_ck,
                &extra_hk,
                AlphaBalance::from(RAO),
                None,
            ),
            pallet_subtensor::Error::<Test>::HotKeyAccountNotExists
        );
        assert_eq!(
            StakingHotkeys::<Test>::get(full_ck).len(),
            MAX_STAKING_HOTKEYS as usize
        );
    });
}

#[test]
fn single_subnet_hotkey_swap_retains_buy_long_only_lockers_that_cannot_follow() {
    new_test_ext().execute_with(|| {
        let netuid = subnet_with_hank();
        let other_netuid = another_subnet(1);
        fund(&validator_coldkey(), START_BALANCE);
        fund(&victim(), START_BALANCE);

        // hank: buy-long-only on (validator, netuid), ordinary stake on (validator, other_netuid),
        // and rejects staking-hotkey growth -> cannot follow the single-subnet swap.
        assert_ok!(SubtensorModule::do_lock_stake(
            &hank(),
            netuid,
            &validator(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        Kind::Buying.open(hank(), netuid, validator());
        assert_eq!(stake_on(hank(), validator(), netuid), 0);
        give_stake(hank(), validator(), other_netuid, LONG_COLLATERAL);
        assert_ok!(SubtensorModule::set_reject_staking_hotkey_growth(
            RuntimeOrigin::signed(hank()),
            true,
        ));

        // victim: buy-long-only on (validator, netuid) AND buy-long-only on
        // (validator, other_netuid), with zero ordinary stake on both subnets, and rejects
        // staking-hotkey growth -> needs a split because of the surviving buy-long on
        // other_netuid, so also cannot follow.
        for n in [netuid, other_netuid] {
            give_stake(victim(), validator(), n, LONG_COLLATERAL);
            assert_ok!(SubtensorModule::do_lock_stake(
                &victim(),
                n,
                &validator(),
                AlphaBalance::from(LONG_COLLATERAL),
            ));
            Kind::Buying.open(victim(), n, validator());
            assert_eq!(stake_on(victim(), validator(), n), 0);
        }
        assert_ok!(SubtensorModule::set_reject_staking_hotkey_growth(
            RuntimeOrigin::signed(victim()),
            true,
        ));

        // alice: buy-long-only on (validator, netuid), stake on (validator, other_netuid),
        // does NOT reject growth and is under the cap -> CAN follow the swap.
        give_stake(alice(), validator(), netuid, LONG_COLLATERAL);
        assert_ok!(SubtensorModule::do_lock_stake(
            &alice(),
            netuid,
            &validator(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        Kind::Buying.open(alice(), netuid, validator());
        assert_eq!(stake_on(alice(), validator(), netuid), 0);
        give_stake(alice(), validator(), other_netuid, LONG_COLLATERAL);

        // Execute the real single-subnet hotkey swap extrinsic.
        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(validator_coldkey()),
            validator(),
            new_validator(),
            Some(netuid),
            false,
        ));

        // hank and victim must stay on validator() with their locks and aggregate contributions.
        for retained in [hank(), victim()] {
            assert_eq!(
                crate::BuyLongPositions::<Test>::get(netuid, retained)
                    .unwrap()
                    .hotkey,
                validator()
            );
            assert_eq!(
                crate::BuyLongLockedCollateral::<Test>::get(netuid, retained)
                    .unwrap()
                    .0,
                validator()
            );
            assert!(pallet_subtensor::LockingColdkeys::<Test>::contains_key((
                netuid,
                validator(),
                retained,
            )));
            assert!(!pallet_subtensor::LockingColdkeys::<Test>::contains_key((
                netuid,
                new_validator(),
                retained,
            )));
        }

        // alice can follow and must move to new_validator().
        assert_eq!(
            crate::BuyLongPositions::<Test>::get(netuid, alice())
                .unwrap()
                .hotkey,
            new_validator()
        );
        assert_eq!(
            crate::BuyLongLockedCollateral::<Test>::get(netuid, alice())
                .unwrap()
                .0,
            new_validator()
        );
        assert!(pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            new_validator(),
            alice(),
        )));
        assert!(!pallet_subtensor::LockingColdkeys::<Test>::contains_key((
            netuid,
            validator(),
            alice(),
        )));

        // Aggregate lock masses split cleanly between validator() (hank + victim) and
        // new_validator() (alice).
        assert_eq!(
            pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, validator())
                .unwrap()
                .locked_mass,
            AlphaBalance::from(2 * LONG_COLLATERAL)
        );
        assert_eq!(
            pallet_subtensor::DecayingHotkeyLock::<Test>::get(netuid, new_validator())
                .unwrap()
                .locked_mass,
            AlphaBalance::from(LONG_COLLATERAL)
        );

        assert_invariants();
    });
}

#[test]
fn followup_3_swap_hotkey_keep_stake_true_retains_buy_long_on_old_hotkey() {
    for single_subnet in [true, false] {
        new_test_ext().execute_with(|| {
            let netuid = subnet_with_hank();
            let validator_ck = Owner::<Test>::get(validator());
            fund(&validator_ck, 1_000 * RAO);
            assert_ok!(SubtensorModule::do_lock_stake(
                &hank(),
                netuid,
                &validator(),
                AlphaBalance::from(LONG_COLLATERAL),
            ));
            Kind::Buying.open(hank(), netuid, validator());

            let scope = single_subnet.then_some(netuid);
            assert_ok!(SubtensorModule::do_swap_hotkey(
                RuntimeOrigin::signed(validator_ck),
                &validator(),
                &new_validator(),
                scope,
                true,
            ));

            // With `keep_stake = true`, the buy-long position and its conviction lock must
            // remain on `old_hotkey` (`validator()`), not move to `new_validator()`.
            let pos = Kind::Buying.position(hank(), netuid).unwrap();
            assert_eq!(pos.hotkey, validator());
            let (source, _) = crate::BuyLongLockedCollateral::<Test>::get(netuid, hank())
                .expect("buy-long lock must remain intact");
            assert_eq!(source, validator());
            assert!(pallet_subtensor::LockingColdkeys::<Test>::contains_key((
                netuid,
                validator(),
                hank()
            )));
            assert!(!pallet_subtensor::LockingColdkeys::<Test>::contains_key((
                netuid,
                new_validator(),
                hank()
            )));
            assert_invariants();
        });
    }
}

#[test]
fn buy_long_only_holder_on_lock_move_updates_staking_hotkeys_even_with_growth_rejected() {
    new_test_ext().execute_with(|| {
        let netuid = subnet_with_hank();
        let validator_ck = Owner::<Test>::get(validator());
        fund(&validator_ck, 1_000 * RAO);
        // Lock all of hank's stake on validator() and open a buy-long so remaining alpha == 0.
        let total = stake_on(hank(), validator(), netuid);
        assert_ok!(SubtensorModule::do_lock_stake(
            &hank(),
            netuid,
            &validator(),
            AlphaBalance::from(total),
        ));
        ensure_block_began(netuid);
        assert_ok!(Lending::open_buy_long(
            RuntimeOrigin::signed(hank()),
            netuid,
            LIFT,
            total,
            validator(),
            0,
        ));
        assert_eq!(stake_on(hank(), validator(), netuid), 0);

        // Fill StakingHotkeys to 64 entries and set ACCOUNT_FLAGS_REJECT_STAKING_HOTKEY_GROWTH.
        StakingHotkeys::<Test>::mutate(hank(), |hotkeys| {
            let mut idx = 50_000u64;
            while hotkeys.len() < 64 {
                let hk = U256::from(idx);
                idx += 1;
                if !hotkeys.contains(&hk) {
                    hotkeys.push(hk);
                }
            }
        });
        pallet_subtensor::AccountFlags::<Test>::insert(
            hank(),
            pallet_subtensor::ACCOUNT_FLAGS_REJECT_STAKING_HOTKEY_GROWTH,
        );

        // Single-subnet swap moves the locked buy-long to `new_validator()`.
        // `on_lock_move` must release `validator()` and insert `new_validator()` in
        // `StakingHotkeys` without growing past 64, so `close_buy_long` succeeds cleanly.
        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(validator_ck),
            validator(),
            new_validator(),
            Some(netuid),
            false,
        ));
        let hotkeys = StakingHotkeys::<Test>::get(hank());
        assert!(hotkeys.contains(&new_validator()));
        assert!(!hotkeys.contains(&validator()));
        assert_eq!(hotkeys.len(), 64);
        assert_invariants();

        // Raise pool price so sellable alpha covers `lifted_tao`, then closing the buy-long
        // must succeed and return collateral to `new_validator()`.
        let alpha = pool_alpha(netuid);
        pallet_subtensor::SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(alpha / 2));
        assert_ok!(Lending::close_buy_long(
            RuntimeOrigin::signed(hank()),
            netuid
        ));
        assert!(stake_on(hank(), new_validator(), netuid) > 0);
        assert_invariants();
    });
}

#[test]
fn rename_all_swap_hotkey_keeps_old_hotkey_for_open_long_and_unlocked_buy_long() {
    for kind in [Kind::Borrow, Kind::Buying] {
        new_test_ext().execute_with(|| {
            let netuid = subnet_with_hank();
            let validator_ck = Owner::<Test>::get(validator());
            fund(&validator_ck, 1_000 * RAO);
            // Open an unlocked position (Borrow or unlocked Buying) while keeping some
            // residual stake on `validator()` so `rename_all` touches `hank()`.
            give_stake(hank(), validator(), netuid, LONG_COLLATERAL);
            kind.open(hank(), netuid, validator());
            assert!(stake_on(hank(), validator(), netuid) > 0);
            assert!(StakingHotkeys::<Test>::get(hank()).contains(&validator()));

            // All-subnet swap (`netuid = None, keep_stake = false`) triggers `rename_all = true`.
            // Because `LongPositions` and unlocked `BuyLongPositions` do not move, `validator()`
            // MUST remain in `StakingHotkeys(hank())`.
            assert_ok!(SubtensorModule::swap_hotkey_v2(
                RuntimeOrigin::signed(validator_ck),
                validator(),
                new_validator(),
                None,
                false,
            ));
            let hotkeys = StakingHotkeys::<Test>::get(hank());
            assert!(
                hotkeys.contains(&validator()),
                "{kind:?}: rename_all must not evict old_hotkey while non-moving lending position exists"
            );
            assert!(hotkeys.contains(&new_validator()));
            assert_invariants();
        });
    }
}

#[test]
fn all_subnets_swap_hotkey_does_not_overflow_256_staking_hotkeys_with_non_moving_position() {
    new_test_ext().execute_with(|| {
        let netuid = subnet_with_hank();
        let validator_ck = Owner::<Test>::get(validator());
        fund(&validator_ck, 1_000 * RAO);
        give_stake(validator_ck, validator(), netuid, 2 * LONG_COLLATERAL);
        Kind::Borrow.open(validator_ck, netuid, validator());
        assert!(stake_on(validator_ck, validator(), netuid) > 0);

        // Fill `StakingHotkeys(validator_ck)` up to `MAX_STAKING_HOTKEYS` (256),
        // keeping `validator()` in the list and excluding `new_validator()`.
        let mut hks = StakingHotkeys::<Test>::get(validator_ck);
        assert!(hks.contains(&validator()));
        let mut next_id = 800_000u64;
        while hks.len() < pallet_subtensor::MAX_STAKING_HOTKEYS as usize {
            let hk = U256::from(next_id);
            next_id += 1;
            if hk != validator() && hk != new_validator() && !hks.contains(&hk) {
                hks.push(hk);
            }
        }
        StakingHotkeys::<Test>::insert(validator_ck, hks);
        assert_eq!(
            StakingHotkeys::<Test>::get(validator_ck).len(),
            pallet_subtensor::MAX_STAKING_HOTKEYS as usize
        );

        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(validator_ck),
            validator(),
            new_validator(),
            None,
            false,
        ));
        let after = StakingHotkeys::<Test>::get(validator_ck);
        assert!(
            after.len() <= pallet_subtensor::MAX_STAKING_HOTKEYS as usize,
            "all-subnets swap must not overflow StakingHotkeys past 256: len={}",
            after.len()
        );
        assert!(
            after.contains(&validator()),
            "all-subnets swap must not evict old_hotkey while a non-moving long exists"
        );
        // Because validator_ck was at 256 and needs a split, its stake must be retained on old_hotkey.
        assert!(stake_on(validator_ck, validator(), netuid) > 0);
        assert_eq!(stake_on(validator_ck, new_validator(), netuid), 0);
    });
}

#[test]
fn all_subnets_swap_hotkey_keeps_old_hotkey_for_dissolving_subnet_stake_and_locked_buy_long() {
    new_test_ext().execute_with(|| {
        let netuid1 = subnet_with_hank();
        let netuid2 = another_subnet(2);
        assert_ok!(Lending::set_is_buy_longing_enabled(
            RuntimeOrigin::root(),
            true
        ));
        let validator_ck = Owner::<Test>::get(validator());
        fund(&validator_ck, 1_000 * RAO);
        give_stake(hank(), validator(), netuid1, LONG_COLLATERAL);
        give_stake(hank(), validator(), netuid2, 2 * LONG_COLLATERAL);
        assert_ok!(SubtensorModule::do_lock_stake(
            &hank(),
            netuid2,
            &validator(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));
        Kind::Buying.open(hank(), netuid2, validator());

        // Mark netuid2 as dissolving and remove it from active NetworksAdded.
        pallet_subtensor::SubnetState::<Test>::insert(
            netuid2,
            pallet_subtensor::SubnetLifecycleState::Dissolving,
        );
        pallet_subtensor::NetworksAdded::<Test>::remove(netuid2);

        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(validator_ck),
            validator(),
            new_validator(),
            None,
            false,
        ));
        let hotkeys = StakingHotkeys::<Test>::get(hank());
        assert!(
            hotkeys.contains(&validator()),
            "all-subnets swap must keep old_hotkey when dissolving-subnet stake/buy-long stays"
        );
        assert!(hotkeys.contains(&new_validator()));
    });
}

#[test]
fn all_subnets_swap_hotkey_keeps_owner_when_retained_lock_and_stake_remain() {
    new_test_ext().execute_with(|| {
        let netuid1 = subnet_with_hank();
        let netuid2 = another_subnet(3);
        let validator_ck = Owner::<Test>::get(validator());
        fund(&validator_ck, 1_000 * RAO);
        give_stake(hank(), validator(), netuid1, LONG_COLLATERAL);
        give_stake(hank(), validator(), netuid2, 2 * LONG_COLLATERAL);

        // Opt hank into rejecting StakingHotkeys growth and open an unlocked BuyLong on netuid2
        // so hank lands in `retained` during an all-subnets swap.
        assert_ok!(SubtensorModule::set_reject_staking_hotkey_growth(
            RuntimeOrigin::signed(hank()),
            true
        ));
        Kind::Buying.open(hank(), netuid2, validator());
        assert_ok!(SubtensorModule::set_perpetual_lock(
            RuntimeOrigin::signed(hank()),
            netuid1,
            true
        ));
        assert_ok!(SubtensorModule::do_lock_stake(
            &hank(),
            netuid1,
            &validator(),
            AlphaBalance::from(LONG_COLLATERAL),
        ));

        assert_ok!(SubtensorModule::swap_hotkey_v2(
            RuntimeOrigin::signed(validator_ck),
            validator(),
            new_validator(),
            None,
            false,
        ));
        // Old hotkey must remain owned by validator_ck so nobody can re-associate it and
        // retained delegators can continue managing their stake and locks.
        assert_eq!(Owner::<Test>::get(validator()), validator_ck);
        assert!(pallet_subtensor::OwnedHotkeys::<Test>::get(validator_ck).contains(&validator()));
        assert_ok!(SubtensorModule::try_associate_hotkey(
            RuntimeOrigin::signed(hank()),
            validator(),
        ));
        assert_eq!(Owner::<Test>::get(validator()), validator_ck);
        assert_invariants();
    });
}
