// This file is part of Substrate.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// 	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

// Tests for Proxy Pallet

#![cfg(test)]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use super::*;
use crate as proxy;
use alloc::{vec, vec::Vec};
use frame::deps::sp_io;
use frame::testing_prelude::*;

type Block = frame_system::mocking::MockBlock<Test>;

construct_runtime!(
    pub enum Test {
        System: frame_system = 1,
        Balances: pallet_balances = 2,
        Proxy: proxy = 3,
        Utility: pallet_utility = 4,
    }
);

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
    type Block = Block;
    type BaseCallFilter = BaseFilter;
    type AccountData = pallet_balances::AccountData<u64>;
}

#[derive_impl(pallet_balances::config_preludes::TestDefaultConfig)]
impl pallet_balances::Config for Test {
    type ReserveIdentifier = [u8; 8];
    type AccountStore = System;
}

impl pallet_utility::Config for Test {
    type RuntimeCall = RuntimeCall;
    type PalletsOrigin = OriginCaller;
    type WeightInfo = ();
    type DerivedAccountPolicy = ();
    type SafeDerivationWeight = ();
}

#[derive(
    Copy,
    Clone,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Encode,
    Decode,
    DecodeWithMemTracking,
    RuntimeDebug,
    MaxEncodedLen,
    scale_info::TypeInfo,
)]
pub enum ProxyType {
    Any,
    JustTransfer,
    JustUtility,
    JustProxy,
}
#[allow(clippy::derivable_impls)]
impl Default for ProxyType {
    fn default() -> Self {
        Self::Any
    }
}
impl frame::traits::InstanceFilter<RuntimeCall> for ProxyType {
    fn filter(&self, c: &RuntimeCall) -> bool {
        match self {
            ProxyType::Any => true,
            ProxyType::JustTransfer => {
                matches!(
                    c,
                    RuntimeCall::Balances(pallet_balances::Call::transfer_allow_death { .. })
                )
            }
            ProxyType::JustUtility => matches!(c, RuntimeCall::Utility { .. }),
            ProxyType::JustProxy => matches!(c, RuntimeCall::Proxy { .. }),
        }
    }
    fn is_superset(&self, o: &Self) -> bool {
        self == &ProxyType::Any || self == o
    }
}
pub struct BaseFilter;
impl Contains<RuntimeCall> for BaseFilter {
    fn contains(c: &RuntimeCall) -> bool {
        match *c {
            // Remark is used as a no-op call in the benchmarking
            RuntimeCall::System(SystemCall::remark { .. }) => true,
            RuntimeCall::System(_) => false,
            _ => true,
        }
    }
}

parameter_types! {
    pub static ProxyDepositBase: u64 = 1;
    pub static ProxyDepositFactor: u64 = 1;
    pub static AnnouncementDepositBase: u64 = 1;
    pub static AnnouncementDepositFactor: u64 = 1;
    pub static ProtectedTestAccount: Option<u64> = None;
    pub static RejectProtectedCreation: bool = false;
}

pub struct ProtectedTestPolicy;
impl Contains<(u64, u64)> for ProtectedTestPolicy {
    fn contains(_: &(u64, u64)) -> bool {
        true
    }
}
impl crate::ProxyAccountPolicy<u64> for ProtectedTestPolicy {
    fn requires_protection(account: &u64) -> bool {
        ProtectedTestAccount::get() == Some(*account)
    }
    fn on_create_protected_pure(
        pure: &u64,
        spawner: &u64,
        proxy_type: &[u8],
        index: u16,
        height: &[u8],
        extrinsic_index: u32,
    ) -> DispatchResult {
        sp_io::storage::set(
            b":protected-pure-test",
            &(pure, spawner, proxy_type, index, height, extrinsic_index).encode(),
        );
        ensure!(
            !RejectProtectedCreation::get(),
            DispatchError::Other("test protection rejected")
        );
        Ok(())
    }
    #[cfg(feature = "runtime-benchmarks")]
    fn setup_protected_benchmark(account: &u64) -> Result<u64, DispatchError> {
        ProtectedTestAccount::set(Some(*account));
        Ok(*account)
    }
}

impl Config for Test {
    type AccountPolicy = ProtectedTestPolicy;
    type RuntimeCall = RuntimeCall;
    type Currency = Balances;
    type ProxyType = ProxyType;
    type ProxyDepositBase = ProxyDepositBase;
    type ProxyDepositFactor = ProxyDepositFactor;
    type MaxProxies = ConstU32<4>;
    type WeightInfo = ();
    type CallHasher = BlakeTwo256;
    type SafeDerivationWeight = ();
    type MaxPending = ConstU32<2>;
    type AnnouncementDepositBase = AnnouncementDepositBase;
    type AnnouncementDepositFactor = AnnouncementDepositFactor;
    type BlockNumberProvider = frame_system::Pallet<Test>;
}

use super::{Call as ProxyCall, Event as ProxyEvent};
use frame_system::Call as SystemCall;
use pallet_balances::{Call as BalancesCall, Error as BalancesError, Event as BalancesEvent};
use pallet_subtensor_utility as pallet_utility;
use pallet_subtensor_utility::{Call as UtilityCall, Event as UtilityEvent};

type SystemError = frame_system::Error<Test>;

pub fn new_test_ext() -> TestState {
    ProtectedTestAccount::set(None);
    RejectProtectedCreation::set(false);
    let mut t = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .unwrap();
    pallet_balances::GenesisConfig::<Test> {
        balances: vec![(1, 10), (2, 10), (3, 10), (4, 10), (5, 3)],
        ..Default::default()
    }
    .assimilate_storage(&mut t)
    .unwrap();
    let mut ext = TestState::new(t);
    ext.execute_with(|| System::set_block_number(1));
    ext
}

#[test]
fn safe_pure_rejects_truncated_account_type_without_reserving_or_writing() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            Proxy::create_safe_pure(RuntimeOrigin::signed(1), ProxyType::Any, 0, 7),
            Error::<Test>::SafeDerivationFailed
        );
        assert_noop!(
            Proxy::kill_safe_pure(RuntimeOrigin::signed(1), 1, ProxyType::Any, 7, 1, 0),
            Error::<Test>::SafeDerivationFailed
        );
        assert_eq!(Balances::reserved_balance(1), 0);
        assert!(!Proxies::<Test>::contains_key(1));
    });
}

#[test]
fn protected_pure_creation_is_atomic_and_preserves_existing_derivation() {
    new_test_ext().execute_with(|| {
        ProtectedTestAccount::set(Some(1));
        assert_noop!(
            Proxy::create_pure(RuntimeOrigin::signed(1), ProxyType::Any, 0, 7),
            Error::<Test>::AccountPolicyViolation
        );
        let pure = Proxy::pure_account(&1, &ProxyType::Any, 7, None).unwrap();
        RejectProtectedCreation::set(true);
        assert_noop!(
            Proxy::create_protected_pure(RuntimeOrigin::signed(1), ProxyType::Any, 0, 7),
            DispatchError::Other("test protection rejected")
        );
        assert!(!Proxies::<Test>::contains_key(pure));
        assert_eq!(Balances::reserved_balance(1), 0);
        assert!(sp_io::storage::get(b":protected-pure-test").is_none());
        RejectProtectedCreation::set(false);
        assert_ok!(Proxy::create_protected_pure(
            RuntimeOrigin::signed(1),
            ProxyType::Any,
            0,
            7
        ));
        assert_eq!(Proxies::<Test>::get(pure).0[0].delegate, 1);
        assert_eq!(Balances::reserved_balance(1), 2);
        let record = sp_io::storage::get(b":protected-pure-test").unwrap();
        assert_eq!(
            record.as_ref(),
            &(
                pure,
                1u64,
                ProxyType::Any.encode(),
                7u16,
                1u64.encode(),
                0u32
            )
                .encode()
        );
        assert_ok!(Proxy::kill_pure(
            RuntimeOrigin::signed(pure),
            1,
            ProxyType::Any,
            7,
            1,
            0
        ));
        assert!(sp_io::storage::get(b":protected-pure-test").is_some());
    });
}

fn last_events(n: usize) -> Vec<RuntimeEvent> {
    frame_system::Pallet::<Test>::events()
        .into_iter()
        .rev()
        .take(n)
        .rev()
        .map(|e| e.event)
        .collect()
}

fn expect_events(e: Vec<RuntimeEvent>) {
    assert_eq!(last_events(e.len()), e);
}

fn call_transfer(dest: u64, value: u64) -> RuntimeCall {
    RuntimeCall::Balances(BalancesCall::transfer_allow_death { dest, value })
}

fn call_batch_with_refund() -> RuntimeCall {
    RuntimeCall::Utility(UtilityCall::batch {
        calls: vec![call_transfer(6, 20), call_transfer(6, 1)],
    })
}

#[test]
fn announcement_works() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            1
        ));
        System::assert_last_event(
            ProxyEvent::ProxyAdded {
                delegator: 1,
                delegatee: 3,
                proxy_type: ProxyType::Any,
                delay: 1,
            }
            .into(),
        );
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(2),
            3,
            ProxyType::Any,
            1
        ));
        assert_eq!(Balances::reserved_balance(3), 0);

        assert_ok!(Proxy::announce(RuntimeOrigin::signed(3), 1, [1; 32].into()));
        let announcements = Announcements::<Test>::get(3);
        assert_eq!(
            announcements.0,
            vec![Announcement {
                real: 1,
                call_hash: [1; 32].into(),
                height: 1
            }]
        );
        assert_eq!(Balances::reserved_balance(3), announcements.1);

        assert_ok!(Proxy::announce(RuntimeOrigin::signed(3), 2, [2; 32].into()));
        let announcements = Announcements::<Test>::get(3);
        assert_eq!(
            announcements.0,
            vec![
                Announcement {
                    real: 1,
                    call_hash: [1; 32].into(),
                    height: 1
                },
                Announcement {
                    real: 2,
                    call_hash: [2; 32].into(),
                    height: 1
                },
            ]
        );
        assert_eq!(Balances::reserved_balance(3), announcements.1);

        assert_noop!(
            Proxy::announce(RuntimeOrigin::signed(3), 2, [3; 32].into()),
            Error::<Test>::TooMany
        );
    });
}

#[test]
fn remove_announcement_works() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            1
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(2),
            3,
            ProxyType::Any,
            1
        ));
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(3), 1, [1; 32].into()));
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(3), 2, [2; 32].into()));
        let e = Error::<Test>::NotFound;
        assert_noop!(
            Proxy::remove_announcement(RuntimeOrigin::signed(3), 1, [0; 32].into()),
            e
        );
        assert_ok!(Proxy::remove_announcement(
            RuntimeOrigin::signed(3),
            1,
            [1; 32].into()
        ));
        let announcements = Announcements::<Test>::get(3);
        assert_eq!(
            announcements.0,
            vec![Announcement {
                real: 2,
                call_hash: [2; 32].into(),
                height: 1
            }]
        );
        assert_eq!(Balances::reserved_balance(3), announcements.1);
    });
}

#[test]
fn reject_announcement_works() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            1
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(2),
            3,
            ProxyType::Any,
            1
        ));
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(3), 1, [1; 32].into()));
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(3), 2, [2; 32].into()));
        let e = Error::<Test>::NotFound;
        assert_noop!(
            Proxy::reject_announcement(RuntimeOrigin::signed(1), 3, [0; 32].into()),
            e
        );
        let e = Error::<Test>::NotFound;
        assert_noop!(
            Proxy::reject_announcement(RuntimeOrigin::signed(4), 3, [1; 32].into()),
            e
        );
        assert_ok!(Proxy::reject_announcement(
            RuntimeOrigin::signed(1),
            3,
            [1; 32].into()
        ));
        let announcements = Announcements::<Test>::get(3);
        assert_eq!(
            announcements.0,
            vec![Announcement {
                real: 2,
                call_hash: [2; 32].into(),
                height: 1
            }]
        );
        assert_eq!(Balances::reserved_balance(3), announcements.1);
    });
}

#[test]
fn announcer_must_be_proxy() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            Proxy::announce(RuntimeOrigin::signed(2), 1, H256::zero()),
            Error::<Test>::NotProxy
        );
    });
}

#[test]
fn calling_proxy_doesnt_remove_announcement() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::Any,
            0
        ));

        let call = Box::new(call_transfer(6, 1));
        let call_hash = BlakeTwo256::hash_of(&call);

        assert_ok!(Proxy::announce(RuntimeOrigin::signed(2), 1, call_hash));
        assert_ok!(Proxy::proxy(RuntimeOrigin::signed(2), 1, None, call));

        // The announcement is not removed by calling proxy.
        let announcements = Announcements::<Test>::get(2);
        assert_eq!(
            announcements.0,
            vec![Announcement {
                real: 1,
                call_hash,
                height: 1
            }]
        );
    });
}

#[test]
fn proxy_propagates_inner_actual_weight() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::Any,
            0
        ));

        let call = RuntimeCall::Proxy(ProxyCall::new_call_variant_proxy(
            1,
            None,
            Box::new(call_batch_with_refund()),
        ));
        let info = call.get_dispatch_info();
        let result = call.dispatch(RuntimeOrigin::signed(2));

        assert_ok!(result);
        assert_ne!(extract_actual_weight(&result, &info), info.call_weight);
    });
}

#[test]
fn proxy_announced_propagates_inner_actual_weight() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::Any,
            1
        ));

        let call = Box::new(call_batch_with_refund());
        assert_ok!(Proxy::announce(
            RuntimeOrigin::signed(2),
            1,
            BlakeTwo256::hash_of(&call)
        ));
        System::set_block_number(2);

        let call = RuntimeCall::Proxy(ProxyCall::new_call_variant_proxy_announced(
            2, 1, None, call,
        ));
        let info = call.get_dispatch_info();
        let result = call.dispatch(RuntimeOrigin::signed(0));

        assert_ok!(result);
        assert_ne!(extract_actual_weight(&result, &info), info.call_weight);
    });
}

#[test]
fn delayed_requires_pre_announcement() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::Any,
            1
        ));
        let call = Box::new(call_transfer(6, 1));
        let e = Error::<Test>::Unannounced;
        assert_noop!(
            Proxy::proxy(RuntimeOrigin::signed(2), 1, None, call.clone()),
            e
        );
        let e = Error::<Test>::Unannounced;
        assert_noop!(
            Proxy::proxy_announced(RuntimeOrigin::signed(0), 2, 1, None, call.clone()),
            e
        );
        let call_hash = BlakeTwo256::hash_of(&call);
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(2), 1, call_hash));
        frame_system::Pallet::<Test>::set_block_number(2);
        assert_ok!(Proxy::proxy_announced(
            RuntimeOrigin::signed(0),
            2,
            1,
            None,
            call.clone()
        ));
    });
}

#[test]
fn proxy_announced_removes_announcement_and_returns_deposit() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            1
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(2),
            3,
            ProxyType::Any,
            1
        ));
        let call = Box::new(call_transfer(6, 1));
        let call_hash = BlakeTwo256::hash_of(&call);
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(3), 1, call_hash));
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(3), 2, call_hash));
        // Too early to execute announced call
        let e = Error::<Test>::Unannounced;
        assert_noop!(
            Proxy::proxy_announced(RuntimeOrigin::signed(0), 3, 1, None, call.clone()),
            e
        );

        frame_system::Pallet::<Test>::set_block_number(2);
        assert_ok!(Proxy::proxy_announced(
            RuntimeOrigin::signed(0),
            3,
            1,
            None,
            call.clone()
        ));
        let announcements = Announcements::<Test>::get(3);
        assert_eq!(
            announcements.0,
            vec![Announcement {
                real: 2,
                call_hash,
                height: 1
            }]
        );
        assert_eq!(Balances::reserved_balance(3), announcements.1);
    });
}

#[test]
fn filtering_works() {
    new_test_ext().execute_with(|| {
        Balances::make_free_balance_be(&1, 1000);
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::Any,
            0
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::JustTransfer,
            0
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            4,
            ProxyType::JustUtility,
            0
        ));

        let call = Box::new(call_transfer(6, 1));
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(2),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(ProxyEvent::ProxyExecuted { result: Ok(()) }.into());
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(3),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(ProxyEvent::ProxyExecuted { result: Ok(()) }.into());
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(4),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(
            ProxyEvent::ProxyExecuted {
                result: Err(SystemError::CallFiltered.into()),
            }
            .into(),
        );

        let derivative_id = Utility::derivative_account_id(1, 0).unwrap();
        Balances::make_free_balance_be(&derivative_id, 1000);
        let inner = Box::new(call_transfer(6, 1));

        let call = Box::new(RuntimeCall::Utility(UtilityCall::as_derivative {
            index: 0,
            call: inner.clone(),
        }));
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(2),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(ProxyEvent::ProxyExecuted { result: Ok(()) }.into());
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(3),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(
            ProxyEvent::ProxyExecuted {
                result: Err(SystemError::CallFiltered.into()),
            }
            .into(),
        );
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(4),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(
            ProxyEvent::ProxyExecuted {
                result: Err(SystemError::CallFiltered.into()),
            }
            .into(),
        );

        let call = Box::new(RuntimeCall::Utility(UtilityCall::batch {
            calls: vec![*inner],
        }));
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(2),
            1,
            None,
            call.clone()
        ));
        expect_events(vec![
            UtilityEvent::BatchCompleted.into(),
            ProxyEvent::ProxyExecuted { result: Ok(()) }.into(),
        ]);
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(3),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(
            ProxyEvent::ProxyExecuted {
                result: Err(SystemError::CallFiltered.into()),
            }
            .into(),
        );
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(4),
            1,
            None,
            call.clone()
        ));
        expect_events(vec![
            UtilityEvent::BatchInterrupted {
                index: 0,
                error: SystemError::CallFiltered.into(),
            }
            .into(),
            ProxyEvent::ProxyExecuted { result: Ok(()) }.into(),
        ]);

        let inner = Box::new(RuntimeCall::Proxy(ProxyCall::new_call_variant_add_proxy(
            5,
            ProxyType::Any,
            0,
        )));
        let call = Box::new(RuntimeCall::Utility(UtilityCall::batch {
            calls: vec![*inner],
        }));
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(2),
            1,
            None,
            call.clone()
        ));
        expect_events(vec![
            UtilityEvent::BatchCompleted.into(),
            ProxyEvent::ProxyExecuted { result: Ok(()) }.into(),
        ]);
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(3),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(
            ProxyEvent::ProxyExecuted {
                result: Err(SystemError::CallFiltered.into()),
            }
            .into(),
        );
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(4),
            1,
            None,
            call.clone()
        ));
        expect_events(vec![
            UtilityEvent::BatchInterrupted {
                index: 0,
                error: SystemError::CallFiltered.into(),
            }
            .into(),
            ProxyEvent::ProxyExecuted { result: Ok(()) }.into(),
        ]);

        let call = Box::new(RuntimeCall::Proxy(ProxyCall::remove_proxies {}));
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(3),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(
            ProxyEvent::ProxyExecuted {
                result: Err(SystemError::CallFiltered.into()),
            }
            .into(),
        );
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(4),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(
            ProxyEvent::ProxyExecuted {
                result: Err(SystemError::CallFiltered.into()),
            }
            .into(),
        );
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(2),
            1,
            None,
            call.clone()
        ));
        expect_events(vec![
            BalancesEvent::<Test>::Unreserved { who: 1, amount: 5 }.into(),
            ProxyEvent::ProxyExecuted { result: Ok(()) }.into(),
        ]);
    });
}

#[test]
fn nested_proxy_intersects_outer_and_inner_authority() {
    new_test_ext().execute_with(|| {
        Balances::make_free_balance_be(&5, 100);
        // Account 2 may use proxy calls as account 1, while account 1 has
        // unrestricted proxy authority over account 5.
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::JustProxy,
            0
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(5),
            1,
            ProxyType::Any,
            0
        ));

        let victim_before = Balances::free_balance(5);
        let recipient_before = Balances::free_balance(6);
        let nested = RuntimeCall::Proxy(ProxyCall::new_call_variant_proxy(
            5,
            Some(ProxyType::Any),
            Box::new(call_transfer(6, 10)),
        ));

        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(2),
            1,
            Some(ProxyType::JustProxy),
            Box::new(nested),
        ));

        assert_eq!(Balances::free_balance(5), victim_before);
        assert_eq!(Balances::free_balance(6), recipient_before);
        assert!(System::events().iter().any(|event| event.event
            == RuntimeEvent::Proxy(ProxyEvent::ProxyExecuted {
                result: Err(SystemError::CallFiltered.into()),
            })));
    });
}

#[test]
fn nested_announced_proxy_intersects_outer_and_inner_authority() {
    new_test_ext().execute_with(|| {
        Balances::make_free_balance_be(&5, 100);
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::JustProxy,
            0
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(5),
            1,
            ProxyType::Any,
            1
        ));

        let transfer = Box::new(call_transfer(6, 10));
        assert_ok!(Proxy::announce(
            RuntimeOrigin::signed(1),
            5,
            BlakeTwo256::hash_of(&transfer)
        ));
        System::set_block_number(2);

        let victim_before = Balances::free_balance(5);
        let recipient_before = Balances::free_balance(6);
        let nested = RuntimeCall::Proxy(ProxyCall::new_call_variant_proxy_announced(
            1,
            5,
            Some(ProxyType::Any),
            transfer,
        ));
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(2),
            1,
            Some(ProxyType::JustProxy),
            Box::new(nested),
        ));

        assert_eq!(Balances::free_balance(5), victim_before);
        assert_eq!(Balances::free_balance(6), recipient_before);
        assert!(System::events().iter().any(|event| event.event
            == RuntimeEvent::Proxy(ProxyEvent::ProxyExecuted {
                result: Err(SystemError::CallFiltered.into()),
            })));
    });
}

// PROTECTED_REGRESSION: restricted proxy cannot create deferred authority; changes require explicit human approval.
#[test]
fn restricted_proxy_cannot_create_deferred_authority() {
    new_test_ext().execute_with(|| {
        // Account 2 has restricted proxy administration over 1, while 1 has an unrestricted
        // delayed proxy over 5. Letting 2 plant an announcement as 1 would detach the future
        // call from the JustProxy filter and let any relayer execute it with account 5's full
        // authority.
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::JustProxy,
            0
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(5),
            1,
            ProxyType::Any,
            1
        ));

        let deferred = Box::new(RuntimeCall::Proxy(ProxyCall::add_proxy {
            delegate: 2,
            proxy_type: ProxyType::Any,
            delay: 0,
        }));
        let call_hash = BlakeTwo256::hash_of(&deferred);
        let announce = RuntimeCall::Proxy(ProxyCall::announce { real: 5, call_hash });

        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(2),
            1,
            Some(ProxyType::JustProxy),
            Box::new(announce),
        ));
        assert!(System::events().iter().any(|event| event.event
            == RuntimeEvent::Proxy(ProxyEvent::ProxyExecuted {
                result: Err(SystemError::CallFiltered.into()),
            })));
        assert!(Announcements::<Test>::get(1).0.is_empty());

        // Direct announcements by the actual delegate keep their existing relayer semantics.
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(1), 5, call_hash));
        assert_eq!(Announcements::<Test>::get(1).0.len(), 1);
    });
}

// PROTECTED_REGRESSION: runtime upgrade invalidates legacy announcements without trapping the deposit; changes require explicit human approval.
#[test]
fn runtime_upgrade_invalidates_legacy_announcements_without_trapping_the_deposit() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(5),
            1,
            ProxyType::Any,
            1
        ));
        let deferred = Box::new(RuntimeCall::System(SystemCall::remark {
            remark: b"post-upgrade".to_vec(),
        }));
        let call_hash = BlakeTwo256::hash_of(&deferred);

        // This entry represents state planted before the restricted-proxy filter existed.
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(1), 5, call_hash));
        let announcement_deposit = Balances::reserved_balance(1);
        assert!(announcement_deposit > 0);

        // Executive runs the upgrade before System::initialize advances block 1 to 2.
        #[cfg(feature = "try-runtime")]
        let snapshot = <Proxy as Hooks<u64>>::pre_upgrade().unwrap();
        <Proxy as Hooks<u64>>::on_runtime_upgrade();
        #[cfg(feature = "try-runtime")]
        assert_ok!(<Proxy as Hooks<u64>>::post_upgrade(snapshot));
        assert_eq!(AnnouncementValidFrom::<Test>::get(), Some(2));
        System::set_block_number(2);

        assert_noop!(
            Proxy::proxy_announced(RuntimeOrigin::signed(4), 1, 5, None, deferred.clone(),),
            Error::<Test>::Unannounced
        );
        assert!(LastCallResult::<Test>::get(5).is_none());

        // Invalid legacy entries remain explicitly removable, returning their reservation.
        assert_ok!(Proxy::remove_announcement(
            RuntimeOrigin::signed(1),
            5,
            call_hash
        ));
        assert_eq!(Balances::reserved_balance(1), 0);

        // Announcements created at or after the boundary retain normal relayer semantics.
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(1), 5, call_hash));
        System::set_block_number(3);
        // Later upgrades must not move the one-time boundary or invalidate safe entries.
        #[cfg(feature = "try-runtime")]
        let snapshot = <Proxy as Hooks<u64>>::pre_upgrade().unwrap();
        <Proxy as Hooks<u64>>::on_runtime_upgrade();
        #[cfg(feature = "try-runtime")]
        assert_ok!(<Proxy as Hooks<u64>>::post_upgrade(snapshot));
        assert_eq!(AnnouncementValidFrom::<Test>::get(), Some(2));
        assert_ok!(Proxy::proxy_announced(
            RuntimeOrigin::signed(4),
            1,
            5,
            None,
            deferred,
        ));
        assert_eq!(LastCallResult::<Test>::get(5), Some(Ok(())));
    });
}

#[test]
fn add_remove_proxies_works() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::Any,
            0
        ));
        assert_noop!(
            Proxy::add_proxy(RuntimeOrigin::signed(1), 2, ProxyType::Any, 0),
            Error::<Test>::Duplicate
        );
        assert_eq!(Balances::reserved_balance(1), 2);
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::JustTransfer,
            0
        ));
        assert_eq!(Balances::reserved_balance(1), 3);
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            0
        ));
        assert_eq!(Balances::reserved_balance(1), 4);
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            4,
            ProxyType::JustUtility,
            0
        ));
        assert_eq!(Balances::reserved_balance(1), 5);
        assert_noop!(
            Proxy::add_proxy(RuntimeOrigin::signed(1), 4, ProxyType::Any, 0),
            Error::<Test>::TooMany
        );
        assert_noop!(
            Proxy::remove_proxy(RuntimeOrigin::signed(1), 3, ProxyType::JustTransfer, 0),
            Error::<Test>::NotFound
        );
        assert_ok!(Proxy::remove_proxy(
            RuntimeOrigin::signed(1),
            4,
            ProxyType::JustUtility,
            0
        ));
        System::assert_last_event(
            ProxyEvent::ProxyRemoved {
                delegator: 1,
                delegatee: 4,
                proxy_type: ProxyType::JustUtility,
                delay: 0,
            }
            .into(),
        );
        assert_eq!(Balances::reserved_balance(1), 4);
        assert_ok!(Proxy::remove_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            0
        ));
        assert_eq!(Balances::reserved_balance(1), 3);
        System::assert_last_event(
            ProxyEvent::ProxyRemoved {
                delegator: 1,
                delegatee: 3,
                proxy_type: ProxyType::Any,
                delay: 0,
            }
            .into(),
        );
        assert_ok!(Proxy::remove_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::Any,
            0
        ));
        assert_eq!(Balances::reserved_balance(1), 2);
        System::assert_last_event(
            ProxyEvent::ProxyRemoved {
                delegator: 1,
                delegatee: 2,
                proxy_type: ProxyType::Any,
                delay: 0,
            }
            .into(),
        );
        assert_ok!(Proxy::remove_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::JustTransfer,
            0
        ));
        assert_eq!(Balances::reserved_balance(1), 0);
        System::assert_last_event(
            ProxyEvent::ProxyRemoved {
                delegator: 1,
                delegatee: 2,
                proxy_type: ProxyType::JustTransfer,
                delay: 0,
            }
            .into(),
        );
        assert_noop!(
            Proxy::add_proxy(RuntimeOrigin::signed(1), 1, ProxyType::Any, 0),
            Error::<Test>::NoSelfProxy
        );
    });
}

#[test]
fn cannot_add_proxy_without_balance() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(5),
            3,
            ProxyType::Any,
            0
        ));
        assert_eq!(Balances::reserved_balance(5), 2);
        assert_noop!(
            Proxy::add_proxy(RuntimeOrigin::signed(5), 4, ProxyType::Any, 0),
            DispatchError::ConsumerRemaining,
        );
    });
}

#[test]
fn proxying_works() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::JustTransfer,
            0
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            0
        ));

        let call = Box::new(call_transfer(6, 1));
        assert_noop!(
            Proxy::proxy(RuntimeOrigin::signed(4), 1, None, call.clone()),
            Error::<Test>::NotProxy
        );
        assert_noop!(
            Proxy::proxy(
                RuntimeOrigin::signed(2),
                1,
                Some(ProxyType::Any),
                call.clone()
            ),
            Error::<Test>::NotProxy
        );
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(2),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(ProxyEvent::ProxyExecuted { result: Ok(()) }.into());
        assert_eq!(Balances::free_balance(6), 1);

        let call = Box::new(RuntimeCall::System(SystemCall::set_code { code: vec![] }));
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(3),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(
            ProxyEvent::ProxyExecuted {
                result: Err(SystemError::CallFiltered.into()),
            }
            .into(),
        );

        let call = Box::new(RuntimeCall::Balances(BalancesCall::transfer_keep_alive {
            dest: 6,
            value: 1,
        }));
        assert_ok!(
            RuntimeCall::Proxy(super::Call::new_call_variant_proxy(1, None, call.clone()))
                .dispatch(RuntimeOrigin::signed(2))
        );
        System::assert_last_event(
            ProxyEvent::ProxyExecuted {
                result: Err(SystemError::CallFiltered.into()),
            }
            .into(),
        );
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(3),
            1,
            None,
            call.clone()
        ));
        System::assert_last_event(ProxyEvent::ProxyExecuted { result: Ok(()) }.into());
        assert_eq!(Balances::free_balance(6), 2);
    });
}

#[test]
fn pure_works() {
    new_test_ext().execute_with(|| {
        Balances::make_free_balance_be(&1, 11); // An extra one for the ED.
        assert_ok!(Proxy::create_pure(
            RuntimeOrigin::signed(1),
            ProxyType::Any,
            0,
            0
        ));
        let anon = Proxy::pure_account(&1, &ProxyType::Any, 0, None).unwrap();
        System::assert_last_event(
            ProxyEvent::PureCreated {
                pure: anon,
                who: 1,
                proxy_type: ProxyType::Any,
                disambiguation_index: 0,
            }
            .into(),
        );

        // other calls to pure allowed as long as they're not exactly the same.
        assert_ok!(Proxy::create_pure(
            RuntimeOrigin::signed(1),
            ProxyType::JustTransfer,
            0,
            0
        ));
        assert_ok!(Proxy::create_pure(
            RuntimeOrigin::signed(1),
            ProxyType::Any,
            0,
            1
        ));
        let anon2 = Proxy::pure_account(&2, &ProxyType::Any, 0, None).unwrap();
        assert_ok!(Proxy::create_pure(
            RuntimeOrigin::signed(2),
            ProxyType::Any,
            0,
            0
        ));
        assert_noop!(
            Proxy::create_pure(RuntimeOrigin::signed(1), ProxyType::Any, 0, 0),
            Error::<Test>::Duplicate
        );
        System::set_extrinsic_index(1);
        assert_ok!(Proxy::create_pure(
            RuntimeOrigin::signed(1),
            ProxyType::Any,
            0,
            0
        ));
        System::set_extrinsic_index(0);
        System::set_block_number(2);
        assert_ok!(Proxy::create_pure(
            RuntimeOrigin::signed(1),
            ProxyType::Any,
            0,
            0
        ));

        let call = Box::new(call_transfer(6, 1));
        assert_ok!(Balances::transfer_allow_death(
            RuntimeOrigin::signed(3),
            anon,
            5
        ));
        assert_ok!(Proxy::proxy(RuntimeOrigin::signed(1), anon, None, call));
        System::assert_last_event(ProxyEvent::ProxyExecuted { result: Ok(()) }.into());
        assert_eq!(Balances::free_balance(6), 1);

        let call = Box::new(RuntimeCall::Proxy(ProxyCall::new_call_variant_kill_pure(
            1,
            ProxyType::Any,
            0,
            1,
            0,
        )));
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(2),
            anon2,
            None,
            call.clone()
        ));
        let de = DispatchError::from(Error::<Test>::NoPermission).stripped();
        System::assert_last_event(ProxyEvent::ProxyExecuted { result: Err(de) }.into());
        assert_noop!(
            Proxy::kill_pure(RuntimeOrigin::signed(1), 1, ProxyType::Any, 0, 1, 0),
            Error::<Test>::NoPermission
        );
        assert_eq!(Balances::free_balance(1), 1);
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(1),
            anon,
            None,
            call.clone()
        ));
        assert_eq!(Balances::free_balance(1), 3);
        assert_noop!(
            Proxy::proxy(RuntimeOrigin::signed(1), anon, None, call.clone()),
            Error::<Test>::NotProxy
        );
    });
}

#[test]
fn poke_deposit_works_for_proxy_deposits() {
    new_test_ext().execute_with(|| {
        // Add a proxy and check initial deposit
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::Any,
            0
        ));
        assert_eq!(Balances::reserved_balance(1), 2); // Base(1) + Factor(1) * 1

        // Change the proxy deposit base to trigger deposit update
        ProxyDepositBase::set(2);
        let result = Proxy::poke_deposit(RuntimeOrigin::signed(1));
        assert_ok!(result.as_ref());
        assert_eq!(result.unwrap().pays_fee, Pays::No);
        assert_eq!(Balances::reserved_balance(1), 3); // New Base(2) + Factor(1) * 1
        System::assert_last_event(
            ProxyEvent::DepositPoked {
                who: 1,
                kind: DepositKind::Proxies,
                old_deposit: 2,
                new_deposit: 3,
            }
            .into(),
        );
        assert!(System::events().iter().any(|record| matches!(
            record.event,
            RuntimeEvent::Proxy(Event::DepositPoked { .. })
        )));
    });
}

#[test]
fn poke_deposit_works_for_announcement_deposits() {
    new_test_ext().execute_with(|| {
        // Setup proxy and make announcement
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            1
        ));
        assert_eq!(Balances::reserved_balance(1), 2); // Base(1) + Factor(1) * 1
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(3), 1, [1; 32].into()));
        let announcements = Announcements::<Test>::get(3);
        assert_eq!(
            announcements.0,
            vec![Announcement {
                real: 1,
                call_hash: [1; 32].into(),
                height: 1
            }]
        );
        assert_eq!(Balances::reserved_balance(3), announcements.1);
        let initial_deposit = Balances::reserved_balance(3);

        // Change announcement deposit base to trigger update
        AnnouncementDepositBase::set(2);
        let result = Proxy::poke_deposit(RuntimeOrigin::signed(3));
        assert_ok!(result.as_ref());
        assert_eq!(result.unwrap().pays_fee, Pays::No);
        let new_deposit = initial_deposit.saturating_add(1); // Base increased by 1
        assert_eq!(Balances::reserved_balance(3), new_deposit);
        System::assert_last_event(
            ProxyEvent::DepositPoked {
                who: 3,
                kind: DepositKind::Announcements,
                old_deposit: initial_deposit,
                new_deposit,
            }
            .into(),
        );
        assert!(System::events().iter().any(|record| matches!(
            record.event,
            RuntimeEvent::Proxy(Event::DepositPoked { .. })
        )));
    });
}

#[test]
fn poke_deposit_charges_fee_when_deposit_unchanged() {
    new_test_ext().execute_with(|| {
        // Add a proxy and check initial deposit
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            0
        ));
        assert_eq!(Balances::reserved_balance(1), 2); // Base(1) + Factor(1) * 1

        // Poke the deposit without changing deposit required and check fee
        let result = Proxy::poke_deposit(RuntimeOrigin::signed(1));
        assert_ok!(result.as_ref());
        assert_eq!(result.unwrap().pays_fee, Pays::Yes); // Pays fee
        assert_eq!(Balances::reserved_balance(1), 2); // No change

        // No event emitted
        assert!(!System::events().iter().any(|record| matches!(
            record.event,
            RuntimeEvent::Proxy(Event::DepositPoked { .. })
        )));

        // Add an announcement and check initial deposit
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(3), 1, [1; 32].into()));
        let announcements = Announcements::<Test>::get(3);
        assert_eq!(
            announcements.0,
            vec![Announcement {
                real: 1,
                call_hash: [1; 32].into(),
                height: 1
            }]
        );
        assert_eq!(Balances::reserved_balance(3), announcements.1);
        let initial_deposit = Balances::reserved_balance(3);

        // Poke the deposit without changing deposit required and check fee
        let result = Proxy::poke_deposit(RuntimeOrigin::signed(3));
        assert_ok!(result.as_ref());
        assert_eq!(result.unwrap().pays_fee, Pays::Yes); // Pays fee
        assert_eq!(Balances::reserved_balance(3), initial_deposit); // No change

        // No event emitted
        assert!(!System::events().iter().any(|record| matches!(
            record.event,
            RuntimeEvent::Proxy(Event::DepositPoked { .. })
        )));
    });
}

#[test]
fn poke_deposit_handles_insufficient_balance() {
    new_test_ext().execute_with(|| {
        // Setup with account that has minimal balance
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(5),
            3,
            ProxyType::Any,
            0
        ));
        let initial_deposit = Balances::reserved_balance(5);

        // Change deposit base to require more than available balance
        ProxyDepositBase::set(10);

        // Poking should fail due to insufficient balance
        assert_noop!(
            Proxy::poke_deposit(RuntimeOrigin::signed(5)),
            BalancesError::<Test, _>::InsufficientBalance,
        );

        // Original deposit should remain unchanged
        assert_eq!(Balances::reserved_balance(5), initial_deposit);
    });
}

#[test]
fn poke_deposit_updates_both_proxy_and_announcement_deposits() {
    new_test_ext().execute_with(|| {
        // Setup both proxy and announcement for the same account
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::Any,
            0
        ));
        assert_eq!(Balances::reserved_balance(1), 2); // Base(1) + Factor(1) * 1
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(2),
            3,
            ProxyType::Any,
            1
        ));
        assert_eq!(Balances::reserved_balance(2), 2); // Base(1) + Factor(1) * 1
        assert_ok!(Proxy::announce(RuntimeOrigin::signed(2), 1, [1; 32].into()));
        let announcements = Announcements::<Test>::get(2);
        assert_eq!(
            announcements.0,
            vec![Announcement {
                real: 1,
                call_hash: [1; 32].into(),
                height: 1
            }]
        );
        assert_eq!(announcements.1, 2); // Base(1) + Factor(1) * 1

        // Record initial deposits
        let initial_proxy_deposit = Proxies::<Test>::get(2).1;
        let initial_announcement_deposit = Announcements::<Test>::get(2).1;

        // Total reserved = deposit for proxy + deposit for announcement
        assert_eq!(
            Balances::reserved_balance(2),
            initial_proxy_deposit.saturating_add(initial_announcement_deposit)
        );

        // Change both deposit requirements
        ProxyDepositBase::set(2);
        AnnouncementDepositBase::set(2);

        // Poke deposits - should update both deposits and emit two events
        let result = Proxy::poke_deposit(RuntimeOrigin::signed(2));
        assert_ok!(result.as_ref());
        assert_eq!(result.unwrap().pays_fee, Pays::No);

        // Check both deposits were updated
        let (_, new_proxy_deposit) = Proxies::<Test>::get(2);
        let (_, new_announcement_deposit) = Announcements::<Test>::get(2);
        assert_eq!(new_proxy_deposit, 3); // Base(2) + Factor(1) * 1
        assert_eq!(new_announcement_deposit, 3); // Base(2) + Factor(1) * 1
        assert_eq!(
            Balances::reserved_balance(2),
            new_proxy_deposit.saturating_add(new_announcement_deposit)
        );

        // Verify both events were emitted in the correct order
        let events = System::events();
        let relevant_events: Vec<_> = events
            .iter()
            .filter(|record| {
                matches!(
                    record.event,
                    RuntimeEvent::Proxy(ProxyEvent::DepositPoked { .. })
                )
            })
            .collect();

        assert_eq!(relevant_events.len(), 2);

        // First event should be for Proxies
        assert_eq!(
            relevant_events[0].event,
            ProxyEvent::DepositPoked {
                who: 2,
                kind: DepositKind::Proxies,
                old_deposit: initial_proxy_deposit,
                new_deposit: new_proxy_deposit,
            }
            .into()
        );

        // Second event should be for Announcements
        assert_eq!(
            relevant_events[1].event,
            ProxyEvent::DepositPoked {
                who: 2,
                kind: DepositKind::Announcements,
                old_deposit: initial_announcement_deposit,
                new_deposit: new_announcement_deposit,
            }
            .into()
        );

        // Poking again should charge fee as nothing changes
        let result = Proxy::poke_deposit(RuntimeOrigin::signed(2));
        assert_ok!(result.as_ref());
        assert_eq!(result.unwrap().pays_fee, Pays::Yes);

        // Verify deposits remained the same
        assert_eq!(Proxies::<Test>::get(2).1, new_proxy_deposit);
        assert_eq!(Announcements::<Test>::get(2).1, new_announcement_deposit);
        assert_eq!(
            Balances::reserved_balance(2),
            new_proxy_deposit.saturating_add(new_announcement_deposit)
        );
    });
}

#[test]
fn poke_deposit_fails_for_unsigned_origin() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            Proxy::poke_deposit(RuntimeOrigin::none()),
            DispatchError::BadOrigin,
        );
    });
}

// PROTECTED_REGRESSION: restricted proxy cannot enable fee sponsorship; changes require explicit human approval.
#[test]
fn restricted_proxy_cannot_enable_fee_sponsorship() {
    for delay in [0, 1] {
        new_test_ext().execute_with(|| {
            assert_ok!(Proxy::add_proxy(
                RuntimeOrigin::signed(1),
                2,
                ProxyType::JustProxy,
                delay
            ));
            let call = Box::new(RuntimeCall::Proxy(ProxyCall::set_real_pays_fee {
                delegate: 2,
                pays_fee: true,
            }));
            if delay == 0 {
                assert_ok!(Proxy::proxy(RuntimeOrigin::signed(2), 1, None, call));
            } else {
                let hash = BlakeTwo256::hash_of(&call);
                assert_ok!(Proxy::announce(RuntimeOrigin::signed(2), 1, hash));
                System::set_block_number(2);
                assert_ok!(Proxy::proxy_announced(
                    RuntimeOrigin::signed(3),
                    2,
                    1,
                    None,
                    call
                ));
            }
            assert_eq!(
                LastCallResult::<Test>::get(1),
                Some(Err(SystemError::CallFiltered.into()))
            );
            assert!(!Proxy::is_real_pays_fee(&1, &2));

            // Consent from the real account works, and its delegate can relinquish it.
            assert_ok!(Proxy::set_real_pays_fee(RuntimeOrigin::signed(1), 2, true));
            assert!(Proxy::is_real_pays_fee(&1, &2));
            if delay == 0 {
                assert_ok!(Proxy::proxy(
                    RuntimeOrigin::signed(2),
                    1,
                    None,
                    Box::new(RuntimeCall::Proxy(ProxyCall::set_real_pays_fee {
                        delegate: 2,
                        pays_fee: false,
                    }))
                ));
                assert!(!Proxy::is_real_pays_fee(&1, &2));
            }
        });
    }
}

// PROTECTED_REGRESSION: restricted outer proxy cannot enable fee sponsorship through a full proxy; changes require explicit human approval.
#[test]
fn restricted_outer_proxy_cannot_enable_fee_sponsorship_through_a_full_proxy() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::JustProxy,
            0
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(3),
            1,
            ProxyType::Any,
            0
        ));
        let grant = Box::new(RuntimeCall::Proxy(ProxyCall::set_real_pays_fee {
            delegate: 1,
            pays_fee: true,
        }));
        let inner = Box::new(RuntimeCall::Proxy(ProxyCall::proxy {
            real: 3,
            force_proxy_type: None,
            call: grant,
        }));
        assert_ok!(Proxy::proxy(RuntimeOrigin::signed(2), 1, None, inner));
        assert_eq!(
            LastCallResult::<Test>::get(3),
            Some(Err(SystemError::CallFiltered.into()))
        );
        assert!(!Proxy::is_real_pays_fee(&3, &1));
    });
}

#[test]
fn full_proxy_can_enable_fee_sponsorship() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::Any,
            0
        ));
        assert_ok!(Proxy::proxy(
            RuntimeOrigin::signed(2),
            1,
            None,
            Box::new(RuntimeCall::Proxy(ProxyCall::set_real_pays_fee {
                delegate: 2,
                pays_fee: true,
            }))
        ));
        assert_eq!(LastCallResult::<Test>::get(1), Some(Ok(())));
        assert!(Proxy::is_real_pays_fee(&1, &2));
    });
}

// PROTECTED_REGRESSION: legacy fee sponsorship requires renewed consent; changes require explicit human approval.
#[test]
fn legacy_fee_sponsorship_requires_renewed_consent() {
    // The old prefix contains no evidence that the real account authorized the opt-in.
    mod legacy {
        use super::*;
        #[frame_support::storage_alias]
        pub type RealPaysFee<T: Config> = StorageDoubleMap<
            Pallet<T>,
            Twox64Concat,
            <T as frame_system::Config>::AccountId,
            Twox64Concat,
            <T as frame_system::Config>::AccountId,
            (),
            OptionQuery,
        >;
    }
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::JustProxy,
            0
        ));
        legacy::RealPaysFee::<Test>::insert(1, 2, ());
        assert!(!Proxy::is_real_pays_fee(&1, &2));
        assert_ok!(Proxy::set_real_pays_fee(RuntimeOrigin::signed(1), 2, true));
        assert!(Proxy::is_real_pays_fee(&1, &2));
        assert_ok!(Proxy::set_real_pays_fee(RuntimeOrigin::signed(1), 2, false));
        assert!(!Proxy::is_real_pays_fee(&1, &2));
    });
}

#[test]
fn set_real_pays_fee_works() {
    new_test_ext().execute_with(|| {
        // Account 1 adds account 3 as proxy
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            0
        ));

        // Account 1 (real) enables real-pays-fee for delegate 3
        assert_ok!(Proxy::set_real_pays_fee(RuntimeOrigin::signed(1), 3, true));
        assert!(Proxy::is_real_pays_fee(&1, &3));
        System::assert_last_event(
            ProxyEvent::RealPaysFeeSet {
                real: 1,
                delegate: 3,
                pays_fee: true,
            }
            .into(),
        );

        // Disable it
        assert_ok!(Proxy::set_real_pays_fee(RuntimeOrigin::signed(1), 3, false));
        assert!(!Proxy::is_real_pays_fee(&1, &3));
        System::assert_last_event(
            ProxyEvent::RealPaysFeeSet {
                real: 1,
                delegate: 3,
                pays_fee: false,
            }
            .into(),
        );
    });
}

#[test]
fn set_real_pays_fee_fails_without_proxy() {
    new_test_ext().execute_with(|| {
        // No proxy relationship between 1 and 3
        assert_noop!(
            Proxy::set_real_pays_fee(RuntimeOrigin::signed(1), 3, true),
            Error::<Test>::NotProxy,
        );
    });
}

#[test]
fn set_real_pays_fee_fails_unsigned() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            Proxy::set_real_pays_fee(RuntimeOrigin::none(), 3, true),
            DispatchError::BadOrigin,
        );
    });
}

#[test]
fn set_real_pays_fee_fails_root() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            Proxy::set_real_pays_fee(RuntimeOrigin::root(), 3, true),
            DispatchError::BadOrigin,
        );
    });
}

#[test]
fn real_pays_fee_cleaned_on_remove_proxy() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            0
        ));
        assert_ok!(Proxy::set_real_pays_fee(RuntimeOrigin::signed(1), 3, true));
        assert!(Proxy::is_real_pays_fee(&1, &3));

        // Remove the proxy
        assert_ok!(Proxy::remove_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            0
        ));

        // Flag should be cleaned up
        assert!(!Proxy::is_real_pays_fee(&1, &3));
    });
}

#[test]
fn real_pays_fee_cleaned_on_remove_proxies() {
    new_test_ext().execute_with(|| {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            2,
            ProxyType::Any,
            0
        ));
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(1),
            3,
            ProxyType::Any,
            0
        ));
        assert_ok!(Proxy::set_real_pays_fee(RuntimeOrigin::signed(1), 2, true));
        assert_ok!(Proxy::set_real_pays_fee(RuntimeOrigin::signed(1), 3, true));
        assert!(Proxy::is_real_pays_fee(&1, &2));
        assert!(Proxy::is_real_pays_fee(&1, &3));

        // Remove all proxies
        assert_ok!(Proxy::remove_proxies(RuntimeOrigin::signed(1)));

        // Both flags should be cleaned up
        assert!(!Proxy::is_real_pays_fee(&1, &2));
        assert!(!Proxy::is_real_pays_fee(&1, &3));
    });
}
