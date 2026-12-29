#![allow(clippy::arithmetic_side_effects, clippy::unwrap_used)]

use frame_support::{assert_noop, assert_ok, storage::with_storage_layer, weights::WeightMeter};
use sp_core::{H160, U256};
use subtensor_runtime_common::{
    GammaBalance, NetUid, TaoBalance,
    rails::{BridgedPayment, OriginChain, Payer, SpenderKind},
};

use super::gamma::{GAMMA, TAO, gamma_subnet, mint, spend as spend_gamma};
use super::mock::*;
use crate::*;

/// The account a bridge holds TAO in while it settles a payment.
const FUNDER: u64 = 8_000;
/// The service that `gamma_subnet` lists.
const SERVICE: u64 = 7_000;
/// A coldkey and a hotkey of its own, with a deposit of gamma once it mints.
const COLDKEY: u64 = 3;
const HOTKEY: u64 = 4;
/// Base, and its EIP-155 chain id.
const BASE: u64 = 8453;
const CHAIN: OriginChain = OriginChain::Evm(BASE);
/// 400 dollars per TAO, as `gamma_subnet` feeds.
const PRICE: u64 = 400 * GAMMA;

/// The address of `byte` on the chain `chain_id`.
fn payer_on(chain_id: u64, byte: u8) -> Payer<U256> {
    Payer::Evm {
        chain_id,
        address: H160::repeat_byte(byte),
    }
}

/// The address of `byte` on Base.
fn payer(byte: u8) -> Payer<U256> {
    payer_on(BASE, byte)
}

fn payment(byte: u8, origin_nonce: u64) -> BridgedPayment<U256> {
    BridgedPayment {
        payer: payer(byte),
        origin_chain: CHAIN,
        origin_nonce,
    }
}

fn spent_by(netuid: NetUid, service: u64, payer: Payer<U256>) -> GammaBalance {
    GammaSpentByPayer::<Test>::get((netuid, U256::from(service), payer))
}

fn spent(netuid: NetUid, service: u64, byte: u8) -> GammaBalance {
    spent_by(netuid, service, payer(byte))
}

/// Spends `tao` from a freshly funded `FUNDER` at `SERVICE` for the payer `byte`.
fn spend(
    netuid: NetUid,
    tao: u64,
    cap: u64,
    byte: u8,
) -> Result<(TaoBalance, AlphaBalance, GammaBalance), sp_runtime::DispatchError> {
    add_balance_to_coldkey_account(&U256::from(FUNDER), TaoBalance::from(tao));
    with_storage_layer(|| {
        SubtensorModule::do_spend_tao_at_service(
            &U256::from(FUNDER),
            netuid,
            &U256::from(SERVICE),
            tao.into(),
            cap,
            payment(byte, 7),
        )
    })
}

#[test]
fn spending_tao_at_a_service_burns_alpha_and_credits_the_payer() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let burned = pallet_alpha_assets::AlphaBurned::<Test>::get(netuid);

        let (tao, alpha, gamma) = spend(netuid, 10 * TAO, u64::MAX, 1).unwrap();

        // The funder paid the TAO, but for what the pool could not take, and holds no stake
        // and no deposit for it.
        assert!(tao <= TaoBalance::from(10 * TAO) && tao >= TaoBalance::from(10 * TAO - 1));
        assert_eq!(
            SubtensorModule::get_coldkey_balance(&U256::from(FUNDER)),
            TaoBalance::from(10 * TAO) - tao
        );
        assert_eq!(GammaDeposits::<Test>::iter_prefix(netuid).count(), 0);
        assert!(StakingHotkeys::<Test>::get(U256::from(FUNDER)).is_empty());
        // The alpha it bought is burned.
        assert!(alpha > AlphaBalance::ZERO);
        assert_eq!(
            pallet_alpha_assets::AlphaBurned::<Test>::get(netuid),
            burned + alpha
        );
        // About 10 TAO at 400 dollars, less the pool's slippage and fee.
        assert!(
            gamma > GammaBalance::from(3_900 * GAMMA) && gamma < GammaBalance::from(4_000 * GAMMA)
        );
        // The payer's total at the service grew by it; the hotkey map is untouched.
        assert_eq!(spent(netuid, SERVICE, 1), gamma);
        assert_eq!(GammaSpent::<Test>::iter_prefix((netuid,)).count(), 0);
        // A payer of another chain has the payer form of the event alone: no hotkey spent.
        assert_eq!(
            spend_events(),
            vec![Event::GammaSpentV2 {
                netuid,
                service: U256::from(SERVICE),
                payer: payer(1),
                origin_chain: CHAIN,
                spender_kind: SpenderKind::Bridge { chain: CHAIN },
                amount: gamma,
                origin_nonce: Some(7),
            }]
        );
    });
}

/// The events of spends, in both forms, in the order they were emitted.
fn spend_events() -> Vec<Event<Test>> {
    System::events()
        .into_iter()
        .filter_map(|record| match record.event {
            RuntimeEvent::SubtensorModule(
                event @ (Event::GammaSpent { .. } | Event::GammaSpentV2 { .. }),
            ) => Some(event),
            _ => None,
        })
        .collect()
}

/// A hotkey's own spend is on record in both forms: by hotkey, as it was before payers of
/// other chains, and by payer, with the hotkey as the payer.
#[test]
fn a_hotkeys_spend_is_on_record_by_hotkey_and_by_payer() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (hotkey, service) = (U256::from(HOTKEY), U256::from(SERVICE));
        mint(netuid, COLDKEY, HOTKEY, TAO);
        System::reset_events();

        for _ in 0..2 {
            assert_ok!(spend_gamma(netuid, HOTKEY, GAMMA));
        }

        // Both totals hold what the hotkey spent.
        let total = GammaBalance::from(2 * GAMMA);
        assert_eq!(GammaSpent::<Test>::get((netuid, service, hotkey)), total);
        assert_eq!(spent_by(netuid, SERVICE, Payer::Ss58(hotkey)), total);
        // Each spend emits both events: the payer form, then the hotkey form.
        let by_payer = Event::GammaSpentV2 {
            netuid,
            service,
            payer: Payer::Ss58(hotkey),
            origin_chain: OriginChain::Bittensor,
            spender_kind: SpenderKind::Hotkey,
            amount: GAMMA.into(),
            origin_nonce: None,
        };
        let by_hotkey = Event::GammaSpent {
            netuid,
            hotkey,
            service,
            amount: GAMMA.into(),
        };
        assert_eq!(
            spend_events(),
            vec![by_payer.clone(), by_hotkey.clone(), by_payer, by_hotkey]
        );
    });
}

/// A spend that fails leaves neither total and no event.
#[test]
fn a_hotkeys_spend_that_fails_is_on_record_nowhere() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        System::reset_events();

        // The hotkey has no deposit.
        assert_noop!(
            spend_gamma(netuid, HOTKEY, GAMMA),
            Error::<Test>::GammaDepositDoesNotExist
        );

        assert_eq!(GammaSpent::<Test>::iter_prefix((netuid,)).count(), 0);
        assert_eq!(GammaSpentByPayer::<Test>::iter_prefix((netuid,)).count(), 0);
        assert!(spend_events().is_empty());
    });
}

/// A bridged spend moves the subnet's pool, burn counter, flow and fees exactly as a mint
/// of the same TAO does, and is worth the same gamma.
#[test]
fn a_bridged_spend_trades_and_is_valued_like_a_mint() {
    let run = |bridged: bool| {
        new_test_ext(1).execute_with(|| {
            let netuid = gamma_subnet();
            let coldkey = U256::from(FUNDER);
            let author = U256::from(MOCK_BLOCK_BUILDER);
            let author_before = SubtensorModule::get_coldkey_balance(&author);
            let flow_before = SubnetTaoFlow::<Test>::get(netuid);
            let gamma = if bridged {
                spend(netuid, 100 * TAO, u64::MAX, 1).unwrap().2
            } else {
                let hotkey = U256::from(8_001);
                add_balance_to_coldkey_account(&coldkey, TaoBalance::from(100 * TAO));
                assert_ok!(SubtensorModule::mint_gamma(
                    RuntimeOrigin::signed(coldkey),
                    hotkey,
                    netuid,
                    (100 * TAO).into(),
                    GammaBalance::from(0),
                    None
                ));
                GammaDeposits::<Test>::get(netuid, hotkey).unwrap().balance
            };
            (
                gamma,
                SubnetTAO::<Test>::get(netuid),
                SubnetAlphaIn::<Test>::get(netuid),
                SubnetAlphaOut::<Test>::get(netuid),
                TotalStake::<Test>::get(),
                SubnetVolume::<Test>::get(netuid),
                pallet_alpha_assets::AlphaBurned::<Test>::get(netuid),
                SubnetTaoFlow::<Test>::get(netuid) - flow_before,
                SubtensorModule::get_coldkey_balance(&author) - author_before,
                SubtensorModule::get_coldkey_balance(&coldkey),
            )
        })
    };
    assert_eq!(run(true), run(false));
}

#[test]
fn a_cap_at_or_above_the_oracle_price_changes_nothing() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let gamma_at = |cap: u64| {
            let mut gamma = GammaBalance::from(0);
            // Each probe is rolled back, so all see the same pool.
            let _ = with_storage_layer(|| {
                gamma = spend(netuid, 10 * TAO, cap, 1)?.2;
                Err::<(), sp_runtime::DispatchError>("probe".into())
            });
            gamma
        };
        assert_eq!(gamma_at(PRICE), gamma_at(u64::MAX));
        assert_eq!(gamma_at(PRICE + 1), gamma_at(u64::MAX));
        assert!(gamma_at(PRICE - PRICE / 100) < gamma_at(u64::MAX));
    });
}

#[test]
fn a_cheaper_market_price_caps_the_gamma() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let gamma_at = |cap: u64| {
            let mut gamma = GammaBalance::from(0);
            // Each probe is rolled back, so all see the same pool.
            let _ = with_storage_layer(|| {
                gamma = spend(netuid, 10 * TAO, cap, 1)?.2;
                Err::<(), sp_runtime::DispatchError>("probe".into())
            });
            u64::from(gamma)
        };
        let at_oracle = gamma_at(u64::MAX);
        // TAO bought at 300 dollars mints three quarters of the credit.
        assert_eq!(gamma_at(300 * GAMMA), at_oracle / 4 * 3);
        assert_eq!(gamma_at(200 * GAMMA), at_oracle / 2);
        // A dearer market mints no more than the oracle allows.
        assert_eq!(gamma_at(900 * GAMMA), at_oracle);
        assert_eq!(spent(netuid, SERVICE, 1), GammaBalance::from(0));
    });
}

#[test]
fn totals_grow_per_payer_and_service() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let (_, _, first) = spend(netuid, 5 * TAO, u64::MAX, 1).unwrap();
        let (_, _, second) = spend(netuid, 5 * TAO, u64::MAX, 1).unwrap();
        let (_, _, other) = spend(netuid, 5 * TAO, u64::MAX, 2).unwrap();
        assert_eq!(spent(netuid, SERVICE, 1), first + second);
        assert_eq!(spent(netuid, SERVICE, 2), other);
        assert_eq!(spent(netuid, SERVICE + 1, 1), GammaBalance::from(0));
        // The same address on another chain is another payer: a contract wallet there may
        // be someone else's.
        add_balance_to_coldkey_account(&U256::from(FUNDER), TaoBalance::from(5 * TAO));
        let (_, _, ethereum) = SubtensorModule::do_spend_tao_at_service(
            &U256::from(FUNDER),
            netuid,
            &U256::from(SERVICE),
            (5 * TAO).into(),
            u64::MAX,
            BridgedPayment {
                payer: payer_on(1, 1),
                origin_chain: OriginChain::Evm(1),
                origin_nonce: 0,
            },
        )
        .unwrap();
        assert_eq!(spent(netuid, SERVICE, 1), first + second);
        assert_eq!(spent_by(netuid, SERVICE, payer_on(1, 1)), ethereum);
        // And a hotkey is a payer of its own, whatever its bytes.
        assert_eq!(
            spent_by(netuid, SERVICE, Payer::Ss58(U256::from(1))),
            GammaBalance::from(0)
        );
    });
}

#[test]
fn bridged_spend_refusals() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let funder = U256::from(FUNDER);
        let service = U256::from(SERVICE);
        add_balance_to_coldkey_account(&funder, TaoBalance::from(10 * TAO));
        let try_spend = |netuid: NetUid, service: U256, tao: u64| {
            SubtensorModule::do_spend_tao_at_service(
                &funder,
                netuid,
                &service,
                tao.into(),
                u64::MAX,
                payment(1, 0),
            )
        };

        assert_noop!(
            try_spend(NetUid::from(99), service, TAO),
            Error::<Test>::SubnetNotExists
        );
        assert_noop!(
            try_spend(netuid, U256::from(SERVICE + 1), TAO),
            Error::<Test>::ServiceDoesNotExist
        );
        assert_noop!(
            try_spend(netuid, service, 11 * TAO),
            Error::<Test>::NotEnoughBalanceToStake
        );
        // Less than a tenth of a gamma.
        assert_noop!(
            with_storage_layer(|| try_spend(netuid, service, 200_000)),
            Error::<Test>::AmountTooLow
        );

        SubnetGammaEnabled::<Test>::insert(netuid, false);
        assert_noop!(
            try_spend(netuid, service, TAO),
            Error::<Test>::GammaDisabled
        );
        SubnetGammaEnabled::<Test>::insert(netuid, true);

        // A stale oracle price values nothing.
        System::set_block_number(System::block_number() + TAO_USD_PRICE_MAX_AGE + 1);
        assert_noop!(
            with_storage_layer(|| try_spend(netuid, service, TAO)),
            Error::<Test>::TaoUsdPriceUnavailable
        );
        assert_eq!(spent(netuid, SERVICE, 1), GammaBalance::from(0));
    });
}

#[test]
fn dissolution_clears_payer_totals() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        spend(netuid, 5 * TAO, u64::MAX, 1).unwrap();
        spend(netuid, 5 * TAO, u64::MAX, 2).unwrap();
        assert_eq!(GammaSpentByPayer::<Test>::iter_prefix((netuid,)).count(), 2);

        let mut meter = WeightMeter::new();
        assert!(SubtensorModule::remove_network_map_parameters(
            netuid, &mut meter
        ));

        assert_eq!(GammaSpentByPayer::<Test>::iter_prefix((netuid,)).count(), 0);
    });
}

/// The TAO that a hotkey is charged for mining: a registration or a commitment.
fn charge_for_mining(netuid: NetUid, hotkey: u64, tao: u64) {
    let coldkey = U256::from(COLDKEY);
    add_balance_to_coldkey_account(&coldkey, TaoBalance::from(2 * tao));
    SubtensorModule::pay_registration_with_result(
        netuid,
        &U256::from(hotkey),
        &coldkey,
        tao.into(),
        TaoBalance::ZERO,
        false,
    )
    .unwrap();
}

/// What a hotkey is charged for mining is on record as its own spend is: in both totals, with
/// both events.
#[test]
fn a_charge_for_mining_is_on_record_by_hotkey_and_by_payer() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let hotkey = U256::from(HOTKEY);
        let service = SubtensorModule::get_mining_gamma_service_account_id();
        System::reset_events();

        charge_for_mining(netuid, HOTKEY, TAO);
        let first = GammaSpent::<Test>::get((netuid, service, hotkey));
        charge_for_mining(netuid, HOTKEY, TAO);
        let total = GammaSpent::<Test>::get((netuid, service, hotkey));

        assert!(first > GammaBalance::ZERO && total > first);
        assert_eq!(
            GammaSpentByPayer::<Test>::get((netuid, service, Payer::Ss58(hotkey))),
            total
        );
        let events = |amount| {
            [
                Event::GammaSpentV2 {
                    netuid,
                    service,
                    payer: Payer::Ss58(hotkey),
                    origin_chain: OriginChain::Bittensor,
                    spender_kind: SpenderKind::Hotkey,
                    amount,
                    origin_nonce: None,
                },
                Event::GammaSpent {
                    netuid,
                    hotkey,
                    service,
                    amount,
                },
            ]
        };
        assert_eq!(
            spend_events(),
            [events(first), events(total - first)].concat()
        );
    });
}

/// Release 605 recorded charges for mining by hotkey alone. The upgrade copies them, and the
/// two totals stay equal as they grow.
#[test]
fn charges_for_mining_before_the_upgrade_are_copied_to_the_payer_totals() {
    use crate::migrations::migrate_backfill_gamma_spent_by_payer::migrate_backfill_gamma_spent_by_payer;

    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let hotkey = U256::from(HOTKEY);
        let service = SubtensorModule::get_mining_gamma_service_account_id();
        let before = GammaBalance::from(500 * GAMMA);
        GammaSpent::<Test>::insert((netuid, service, hotkey), before);

        migrate_backfill_gamma_spent_by_payer::<Test>();
        charge_for_mining(netuid, HOTKEY, TAO);

        let total = GammaSpent::<Test>::get((netuid, service, hotkey));
        assert!(total > before);
        assert_eq!(
            GammaSpentByPayer::<Test>::get((netuid, service, Payer::Ss58(hotkey))),
            total
        );
    });
}

/// The protocol's mining account takes no payment: neither a hotkey's spend nor a bridged one.
#[test]
fn the_mining_account_is_no_service_to_pay_at() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let service = SubtensorModule::get_mining_gamma_service_account_id();
        mint(netuid, COLDKEY, HOTKEY, TAO);
        add_balance_to_coldkey_account(&U256::from(FUNDER), TaoBalance::from(TAO));

        assert_noop!(
            SubtensorModule::spend_gamma(
                RuntimeOrigin::signed(U256::from(HOTKEY)),
                service,
                netuid,
                GAMMA.into()
            ),
            Error::<Test>::ServiceDoesNotExist
        );
        assert_noop!(
            SubtensorModule::do_spend_tao_at_service(
                &U256::from(FUNDER),
                netuid,
                &service,
                TAO.into(),
                u64::MAX,
                payment(1, 7),
            ),
            Error::<Test>::ServiceDoesNotExist
        );
    });
}
