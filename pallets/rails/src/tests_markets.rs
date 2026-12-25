//! The markets that the hub opens, lists and renames by itself ([`crate::markets`]).
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use frame_support::{assert_ok, traits::Hooks, weights::Weight};
use sp_core::{H160, H256};
use sp_runtime::Permill;
use subtensor_runtime_common::{
    NetUid, TaoBalance, TusdBalance,
    rails::{OriginChain, RailsStaking, StableAsset, SubnetStatus},
};

use crate::{
    AlphaTokenCode, Destination, Error, MarketBlocklist, MarketRules, MarketStatus, Markets,
    Message, Outbox, Pending, SpokeAsset, Tokens, mock::*, tests::*,
};

const MIN_AGE: u64 = 100;
const MIN_POOL: u64 = 1_000 * UNIT;

fn rules() -> MarketRules {
    MarketRules {
        automatic: true,
        min_age: MIN_AGE,
        min_pool_tao: TaoBalance::from(MIN_POOL),
        cap_share: Permill::from_percent(20),
        per_block: 2,
    }
}

/// The rules on, the subnets old enough, and both bridges with the hash of their tokens'
/// code.
fn automatic() {
    assert_ok!(Rails::set_market_rules(RuntimeOrigin::root(), rules()));
    System::set_block_number(10 * MIN_AGE);
    for bridge in [BASE, ETHEREUM] {
        assert_ok!(Rails::set_alpha_token_code(
            RuntimeOrigin::root(),
            bridge,
            H256::repeat_byte(0xC0)
        ));
    }
}

/// One block's walk, with all the weight it wants.
fn walk() {
    Rails::on_idle(System::block_number(), Weight::MAX);
}

/// Enough walks to look at every netuid of the mock.
fn walk_around() {
    for _ in 0..(NETUID_BOUND / 8 + 1) {
        walk();
        flush();
    }
}

fn set_pool(raw: u16, tao: u64) {
    Pools::insert(netuid(raw), (tao, 2 * tao));
}

fn listings(bridge: u32) -> Vec<u16> {
    let mut netuids: Vec<u16> = Tokens::<Test>::iter_prefix(bridge)
        .filter_map(|(asset, _)| match asset {
            SpokeAsset::Alpha(netuid) => Some(u16::from(netuid)),
            _ => None,
        })
        .collect();
    netuids.sort();
    netuids
}

#[test]
fn the_hub_opens_and_lists_every_subnet_that_qualifies() {
    new_test_ext().execute_with(|| {
        automatic();
        add_subnet(1, "Apex");
        add_subnet(2, "Young");
        RegisteredAt::insert(netuid(2), 10 * MIN_AGE - 1);
        add_subnet(3, "Thin");
        set_pool(3, MIN_POOL - 1);
        add_subnet(4, "Blocked");
        assert_ok!(Rails::set_market_blocked(
            RuntimeOrigin::root(),
            netuid(4),
            true
        ));
        add_subnet(64, "Chutes");
        set_pool(64, 5 * MIN_POOL);

        walk_around();

        let opened: Vec<u16> = Markets::<Test>::iter_keys().map(u16::from).collect();
        assert_eq!(opened.len(), 2);
        assert!(opened.contains(&1) && opened.contains(&64));
        // The cap is a fifth of the alpha in the pool.
        assert_eq!(
            Markets::<Test>::get(netuid(64)).unwrap().cap,
            (2 * 5 * MIN_POOL / 5).into()
        );
        System::assert_has_event(
            crate::Event::MarketOpened {
                netuid: netuid(64),
                generation: 1,
                automatic: true,
                market: netuid(64),
            }
            .into(),
        );
        for bridge in [BASE, ETHEREUM] {
            assert_eq!(listings(bridge), vec![1, 64]);
        }
        // The token is where the portal will create it.
        assert_eq!(
            Tokens::<Test>::get(BASE, SpokeAsset::Alpha(netuid(64)))
                .unwrap()
                .address,
            Rails::alpha_token_address(BASE, netuid(64)).unwrap()
        );
        assert_invariants();
    });
}

#[test]
fn nothing_opens_by_itself_with_the_rules_off() {
    new_test_ext().execute_with(|| {
        automatic();
        assert_ok!(Rails::set_market_rules(
            RuntimeOrigin::root(),
            MarketRules {
                automatic: false,
                ..rules()
            }
        ));
        add_subnet(1, "Apex");
        walk_around();
        assert_eq!(Markets::<Test>::iter().count(), 0);
    });
}

#[test]
fn a_bridge_without_the_code_of_its_tokens_waits() {
    new_test_ext().execute_with(|| {
        automatic();
        AlphaTokenCode::<Test>::remove(ETHEREUM);
        add_subnet(1, "Apex");
        walk_around();
        assert_eq!(listings(BASE), vec![1]);
        assert!(listings(ETHEREUM).is_empty());

        assert_ok!(Rails::set_alpha_token_code(
            RuntimeOrigin::root(),
            ETHEREUM,
            H256::repeat_byte(0xC0)
        ));
        walk_around();
        assert_eq!(listings(ETHEREUM), vec![1]);
    });
}

#[test]
fn listings_are_paced_and_never_fill_a_queue() {
    new_test_ext().execute_with(|| {
        automatic();
        for raw in 1..=20 {
            add_subnet(raw, "Subnet");
        }
        // Nothing is delivered: the queues fill as far as the hub lets listings fill them.
        for _ in 0..40 {
            let before = outbox().len();
            walk();
            assert!(outbox().len() - before <= rules().per_block as usize);
            for bridge in [BASE, ETHEREUM] {
                // One place stays free for the message that grants order slots.
                assert!(Pending::<Test>::get(bridge) < MAX_OUTBOX);
            }
        }
        // Once the portals take the messages, the listings go on to the end.
        for _ in 0..40 {
            flush();
            walk();
        }
        assert_eq!(listings(BASE).len(), 20);
        assert_eq!(listings(ETHEREUM).len(), 20);
    });
}

#[test]
fn a_started_bridge_gets_every_open_market() {
    new_test_ext().execute_with(|| {
        automatic();
        add_subnet(1, "Apex");
        add_subnet(2, "Bravo");
        // A bridge that has not started is not listed on.
        assert_ok!(Tusd::set_bridge(
            RuntimeOrigin::root(),
            7,
            pallet_tusd::BridgeRoute {
                origin: OriginChain::Evm(10),
                domain: 10,
                portal: portal(7),
                asset: StableAsset::Usdc,
            },
            TusdBalance::from(u64::MAX / 4),
            TusdBalance::from(u64::MAX / 4),
            1,
        ));
        assert_ok!(Rails::set_alpha_token_code(
            RuntimeOrigin::root(),
            7,
            H256::repeat_byte(0xC0)
        ));
        walk_around();
        assert_eq!(Markets::<Test>::iter().count(), 2);
        assert!(listings(7).is_empty());

        assert_ok!(Rails::start(
            RuntimeOrigin::root(),
            crate::StartTarget::Bridge(7)
        ));
        for _ in 0..(NETUID_BOUND / 8 + 1) {
            walk();
            for nonce in 0..crate::NextMessage::<Test>::get(7) {
                if Outbox::<Test>::contains_key(7, nonce) {
                    assert_ok!(sign_message(0, 7, nonce));
                    assert_ok!(attest(
                        0,
                        crate::Attestation::Delivered { bridge: 7, nonce }
                    ));
                }
            }
        }
        assert_eq!(listings(7), vec![1, 2]);
    });
}

#[test]
fn a_thin_pool_takes_sales_only() {
    new_test_ext().execute_with(|| {
        automatic();
        open_market(CHUTES, "Chutes");
        let buy = Destination::Alpha {
            netuid: netuid(CHUTES),
            to: wallet(),
        };
        let shares = settled(SpokeAsset::Stable, 4_000 * UNIT, buy.clone());
        flush();

        set_pool(CHUTES, MIN_POOL - 1);
        assert_eq!(
            Rails::market_status(netuid(CHUTES)),
            Some(MarketStatus::SalesOnly)
        );
        assert_eq!(
            refunded(SpokeAsset::Stable, 4_000 * UNIT, buy),
            Error::<Test>::MarketSalesOnly.into()
        );
        flush();
        // Holders still sell.
        settled(
            SpokeAsset::Alpha(netuid(CHUTES)),
            shares,
            Destination::Stable {
                to: wallet(),
                coin: 0,
            },
        );
        assert_invariants();
    });
}

#[test]
fn a_blocked_market_takes_sales_only_and_is_not_listed() {
    new_test_ext().execute_with(|| {
        automatic();
        open_market(CHUTES, "Chutes");
        assert_ok!(Rails::set_market_blocked(
            RuntimeOrigin::root(),
            netuid(CHUTES),
            true
        ));
        assert!(MarketBlocklist::<Test>::contains_key(netuid(CHUTES)));
        assert_eq!(
            refunded(
                SpokeAsset::Stable,
                4_000 * UNIT,
                Destination::Alpha {
                    netuid: netuid(CHUTES),
                    to: wallet(),
                }
            ),
            Error::<Test>::MarketSalesOnly.into()
        );
        flush();
        walk_around();
        // Listed on Base by hand before; the hub lists it nowhere else.
        assert!(listings(ETHEREUM).is_empty());
    });
}

#[test]
fn a_token_takes_the_new_name_of_its_subnet() {
    new_test_ext().execute_with(|| {
        automatic();
        add_subnet(5, "");
        walk_around();
        let token = Tokens::<Test>::get(BASE, SpokeAsset::Alpha(netuid(5))).unwrap();
        assert_eq!(token.name.to_vec(), b"Subnet 5".to_vec());
        assert_eq!(token.symbol.to_vec(), b"SN5".to_vec());

        // The subnet publishes a name.
        add_subnet(5, "Echo Labs");
        walk_around();
        let token = Tokens::<Test>::get(BASE, SpokeAsset::Alpha(netuid(5))).unwrap();
        assert_eq!(token.name.to_vec(), b"Echo Labs".to_vec());
        // The symbol stays.
        assert_eq!(token.symbol.to_vec(), b"SN5".to_vec());
        System::assert_has_event(
            crate::Event::TokenRenamed {
                bridge: BASE,
                netuid: netuid(5),
                name: b"Echo Labs".to_vec().try_into().unwrap(),
            }
            .into(),
        );
    });
}

/// A subnet that changes its name again within a day waits for its token's next rename:
/// each rename is a message that the relayer pays for.
#[test]
fn a_token_is_renamed_at_most_once_a_day() {
    new_test_ext().execute_with(|| {
        automatic();
        add_subnet(5, "");
        walk_around();
        add_subnet(5, "Echo");
        walk_around();
        add_subnet(5, "Echo Labs");
        walk_around();
        let name = |at| {
            Tokens::<Test>::get(at, SpokeAsset::Alpha(netuid(5)))
                .unwrap()
                .name
        };
        assert_eq!(name(BASE).to_vec(), b"Echo".to_vec());
        System::set_block_number(
            System::block_number() + u64::from(crate::markets::RENAME_INTERVAL),
        );
        walk_around();
        assert_eq!(name(BASE).to_vec(), b"Echo Labs".to_vec());
    });
}

#[test]
fn a_rename_is_queued_once() {
    new_test_ext().execute_with(|| {
        automatic();
        add_subnet(5, "");
        walk_around();
        add_subnet(5, "Echo");
        let mut renames = 0;
        for _ in 0..(3 * (NETUID_BOUND / 8 + 1)) {
            walk();
            renames += flush()
                .iter()
                .filter(|outbound| matches!(outbound.message, Message::RenameToken { .. }))
                .count();
        }
        assert_eq!(renames, 2);
    });
}

#[test]
fn a_dissolved_subnets_token_keeps_its_name() {
    new_test_ext().execute_with(|| {
        automatic();
        add_subnet(1, "Apex");
        walk_around();
        flush();
        // The subnet and its name are gone: the token keeps the name its holders know.
        set_subnet_status(1, SubnetStatus::Absent);
        for _ in 0..(2 * (NETUID_BOUND / 8 + 1)) {
            walk();
            assert!(
                !flush()
                    .iter()
                    .any(|outbound| matches!(outbound.message, Message::RenameToken { .. }))
            );
        }
        let token = Tokens::<Test>::get(BASE, SpokeAsset::Alpha(netuid(1))).unwrap();
        assert_eq!(token.name.to_vec(), b"Apex".to_vec());
    });
}

#[test]
fn a_dissolved_subnet_is_not_listed() {
    new_test_ext().execute_with(|| {
        automatic();
        add_subnet(1, "Apex");
        walk_around();
        AlphaTokenCode::<Test>::remove(ETHEREUM);
        set_subnet_status(1, SubnetStatus::Dissolving);
        assert_eq!(
            Rails::market_status(netuid(1)),
            Some(MarketStatus::WindingDown)
        );
        assert_ok!(Rails::set_alpha_token_code(
            RuntimeOrigin::root(),
            ETHEREUM,
            H256::repeat_byte(0xC1)
        ));
        Tokens::<Test>::remove(ETHEREUM, SpokeAsset::Alpha(netuid(1)));
        walk_around();
        assert!(listings(ETHEREUM).is_empty());
        // A netuid registered again is a new subnet: it gets a market only by the admin,
        // after the old one has wound down.
        add_subnet(1, "Apex");
        assert_eq!(
            MockStaking::subnet_status(netuid(1)),
            SubnetStatus::Live { generation: 1 }
        );
    });
}

#[test]
fn the_markets_of_a_bridge_say_what_they_take() {
    new_test_ext().execute_with(|| {
        automatic();
        add_subnet(1, "Apex");
        add_subnet(2, "Bravo");
        walk_around();
        set_pool(2, MIN_POOL - 1);
        let mut views = Rails::markets_of(BASE);
        views.sort_by_key(|view| u16::from(view.netuid));
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].status, MarketStatus::Open);
        assert_eq!(views[0].token.name.to_vec(), b"Apex".to_vec());
        assert_eq!(views[1].status, MarketStatus::SalesOnly);
    });
}

/// EIP-1014's second example: deployer 0xdeadbeef00…, salt 0, init code 0x00.
#[test]
fn the_token_address_is_the_portals_create2_address() {
    new_test_ext().execute_with(|| {
        let mut deployer = [0u8; 32];
        deployer[12..16].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        assert_ok!(Tusd::set_bridge(
            RuntimeOrigin::root(),
            9,
            pallet_tusd::BridgeRoute {
                origin: OriginChain::Evm(9),
                domain: 9,
                portal: H256(deployer),
                asset: StableAsset::Usdc,
            },
            TusdBalance::from(1),
            TusdBalance::from(1),
            1,
        ));
        assert_eq!(Rails::alpha_token_address(9, NetUid::from(0)), None);
        assert_ok!(Rails::set_alpha_token_code(
            RuntimeOrigin::root(),
            9,
            H256(sp_io::hashing::keccak_256(&[0u8]))
        ));
        assert_eq!(
            Rails::alpha_token_address(9, NetUid::from(0)),
            Some(H160::from_slice(
                &hex::decode("B928f69Bb1D91Cd65274e3c79d8986362984fDA3").unwrap()
            ))
        );
    });
}
