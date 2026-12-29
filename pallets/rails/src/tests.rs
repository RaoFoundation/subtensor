#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use frame_support::{assert_noop, assert_ok, traits::Hooks, weights::Weight};
use sp_core::{H160, H256};
use sp_runtime::DispatchError;
use subtensor_runtime_common::{NetUid, TaoBalance, TusdBalance, rails::OriginChain};

use crate::{
    AlphaSupply, Attestation, Destination, Error, Event, Markets, Message, NativeAsset,
    NextMessage, NextOrder, Order, OrderLimit, OrderVoters, Outbound, Outbox, Outcome, Paused,
    Pending, RailsStaking, Receipts, SpokeAsset, SubnetStatus, TaoCap, TaoShares, TaoSupply,
    TokenInfo, Tokens,
    mock::*,
    router::{RATE_SCALE, VIRTUAL, alpha_for_shares, rate, shares_for_alpha},
    transport::{attestation_digest, checkpoint_digest},
    wire,
};

/// What an order that the hub did not settle leaves: the validators' word, which the
/// hub acts on once it can.
macro_rules! assert_not_settled {
    ($result:expr, $error:expr $(,)?) => {
        assert_eq!($result, Err($error.into()))
    };
}

pub(crate) const ALICE: AccountId = account(1);
pub(crate) const BOB: AccountId = account(2);
pub(crate) const SERVICE: AccountId = account(77);
/// An account that takes no credits.
pub(crate) const STRANGER: AccountId = account(78);
pub(crate) const CHUTES: u16 = 64;
pub(crate) const LIUM: u16 = 51;

pub(crate) fn payer() -> H160 {
    H160::repeat_byte(0xAA)
}

pub(crate) fn wallet() -> H160 {
    H160::repeat_byte(0xBB)
}

pub(crate) fn netuid(raw: u16) -> NetUid {
    NetUid::from(raw)
}

pub(crate) fn order(
    source: SpokeAsset,
    amount: u64,
    destination: Destination<AccountId>,
) -> Order<AccountId> {
    Order {
        nonce: NextOrder::<Test>::get(BASE),
        payer: payer(),
        source,
        coin: 0,
        amount,
        destination,
        min_out: 0,
        deadline: u64::MAX,
    }
}

/// Bridge validator `index` attests `attestation`, as its offchain worker would.
pub(crate) fn attest(index: u8, attestation: Attestation) -> sp_runtime::DispatchResult {
    let signature = sign_as(
        index,
        &attestation_digest(HUB_DOMAIN, Rails::genesis_hash(), &attestation),
    );
    Rails::attest(RuntimeOrigin::none(), attestation, signature)
        .map(|_| ())
        .map_err(|error| error.error)
}

/// The bridge validators attest `order` from the portal of `bridge`, one after another
/// until the hub settles it. An order that they attested before and the hub could not
/// settle yet is tried again. Fails with why the hub did not settle it.
pub(crate) fn execute_on(bridge: u32, order: Order<AccountId>) -> sp_runtime::DispatchResult {
    let nonce = order.nonce;
    let body: crate::OrderBody = wire::encode_order(&order)
        .try_into()
        .expect("an order fits");
    // A validator does not attest an order that the hub took already.
    if NextOrder::<Test>::get(bridge) > nonce {
        attest(
            0,
            Attestation::Order {
                bridge,
                nonce,
                body,
            },
        )?;
        return Err(Error::<Test>::OrderOutOfSequence.into());
    }
    let validators = crate::BridgeAuthorities::<Test>::get();
    let mut attested = false;
    for index in 0..8u8 {
        let Some(position) = validators
            .iter()
            .position(|member| *member == validator(index))
        else {
            continue;
        };
        if NextOrder::<Test>::get(bridge) > nonce {
            break;
        }
        if OrderVoters::<Test>::get(bridge, nonce).contains(&validators[position]) {
            continue;
        }
        attest(
            index,
            Attestation::Order {
                bridge,
                nonce,
                body: body.clone(),
            },
        )?;
        attested = true;
    }
    if !attested {
        Rails::settle_next(bridge);
    }
    if NextOrder::<Test>::get(bridge) > nonce {
        return Ok(());
    }
    Err(if Paused::<Test>::get() {
        Error::<Test>::Paused.into()
    } else if !pallet_tusd::Bridges::<Test>::get(bridge).is_some_and(|terms| terms.enabled) {
        Error::<Test>::BridgeDisabled.into()
    } else if nonce != NextOrder::<Test>::get(bridge) {
        Error::<Test>::OrderOutOfSequence.into()
    } else {
        Error::<Test>::OutboxFull.into()
    })
}

pub(crate) fn execute(order: Order<AccountId>) -> sp_runtime::DispatchResult {
    execute_on(BASE, order)
}

/// Settles an order from Base and returns what became of it.
pub(crate) fn settle(
    source: SpokeAsset,
    amount: u64,
    destination: Destination<AccountId>,
) -> Outcome {
    let order = order(source, amount, destination);
    let nonce = order.nonce;
    assert_ok!(execute(order));
    assert_hub_empty();
    Receipts::<Test>::get(BASE, nonce).unwrap().outcome
}

/// Settles an order that must succeed and returns what it delivered.
pub(crate) fn settled(source: SpokeAsset, amount: u64, destination: Destination<AccountId>) -> u64 {
    match settle(source, amount, destination) {
        Outcome::Settled { amount_out } => amount_out,
        other => panic!("order was not settled: {other:?}"),
    }
}

/// Settles an order that must be refunded and returns why.
pub(crate) fn refunded(
    source: SpokeAsset,
    amount: u64,
    destination: Destination<AccountId>,
) -> DispatchError {
    let queued = outbox().len();
    let nonce = NextOrder::<Test>::get(BASE);
    let outcome = settle(source, amount, destination);
    let Outcome::Refunded { error } = outcome else {
        panic!("order was not refunded: {outcome:?}");
    };
    // The spoke is told to give back exactly what it took.
    let messages = outbox();
    assert_eq!(messages.len(), queued + 1);
    assert_eq!(
        messages.last().unwrap().message,
        Message::Credit {
            asset: source,
            to: payer(),
            amount,
            order: Some(nonce),
            refund: true,
            rate: 0,
            order_limit: 0,
            coin: 0,
        }
    );
    error
}

/// The bridges of the mock whose spokes receive messages.
const SPOKES: [u32; 2] = [BASE, ETHEREUM];

/// Every message that waits for delivery, bridge by bridge, each queue in order.
pub(crate) fn outbox() -> Vec<Outbound> {
    SPOKES
        .into_iter()
        .flat_map(|bridge| {
            let mut queue: Vec<Outbound> = Outbox::<Test>::iter_prefix(bridge)
                .map(|(nonce, record)| Outbound {
                    bridge,
                    nonce,
                    message: record.message,
                })
                .collect();
            queue.sort_by_key(|outbound| outbound.nonce);
            queue
        })
        .collect()
}

/// The validator signs message `nonce` of `bridge`.
pub(crate) fn sign_message(index: u8, bridge: u32, nonce: u64) -> sp_runtime::DispatchResult {
    let record = Outbox::<Test>::get(bridge, nonce).expect("the message waits");
    let checkpoint = sign_as(
        index,
        &checkpoint_digest(
            HUB_DOMAIN,
            Rails::hook_id(),
            record.root,
            record.leaf,
            record.id,
        ),
    );
    attest(
        index,
        Attestation::Signature {
            bridge,
            nonce,
            signature: checkpoint,
        },
    )
}

/// The validator signs every waiting message, a relayer delivers each, and the validator
/// attests the deliveries.
pub(crate) fn flush() -> Vec<Outbound> {
    let sent = outbox();
    for outbound in sent.iter() {
        assert_ok!(sign_message(0, outbound.bridge, outbound.nonce));
        assert_ok!(attest(
            0,
            Attestation::Delivered {
                bridge: outbound.bridge,
                nonce: outbound.nonce,
            }
        ));
    }
    sent
}

/// Puts the existential deposit in the alpha vault, as its first stake or spend would
/// leave it there, so that a test can count in whole amounts. The vault is the same for
/// every subnet: it needs the deposit once.
pub(crate) fn keep_vault_alive(_netuid: u16) {
    let vault = Rails::alpha_vault();
    let held = u64::from(Balances::free_balance(&vault));
    fund_tao(vault, EXISTENTIAL_DEPOSIT.saturating_sub(held));
}

/// Opens a market for a new subnet and lists its token on Base.
pub(crate) fn open_market(raw: u16, name: &str) {
    add_subnet(raw, name);
    keep_vault_alive(raw);
    assert_ok!(Rails::open_market(
        RuntimeOrigin::root(),
        netuid(raw),
        (1_000_000 * UNIT).into()
    ));
    assert_ok!(Rails::list_market(
        RuntimeOrigin::root(),
        netuid(raw),
        BASE,
        H160::repeat_byte(raw as u8)
    ));
    flush();
}

fn hub_tao() -> u64 {
    Balances::free_balance(Rails::hub_account()).into()
}

pub(crate) fn assert_hub_empty() {
    assert_eq!(hub_tao(), 0, "TAO was left in the hub account");
    assert_eq!(
        Tusd::balance(&Rails::hub_account()),
        TusdBalance::from(0),
        "tUSD was left in the hub account"
    );
}

pub(crate) fn outstanding(bridge: u32) -> u64 {
    pallet_tusd::BridgeOutstanding::<Test>::get(bridge).into()
}

pub(crate) fn assert_invariants() {
    assert_hub_empty();
    Tusd::do_try_state().unwrap();
    Pool::do_try_state().unwrap();
    Rails::do_try_state().unwrap();
    // A live market's vault covers its shares.
    for (market, terms) in Markets::<Test>::iter() {
        let staked: u64 = MockStaking::staked(&Rails::alpha_vault(), market).into();
        if matches!(
            MockStaking::subnet_status(market),
            SubnetStatus::Live { .. }
        ) {
            assert!(alpha_for_shares(terms.shares, staked, terms.shares).unwrap() <= staked);
        }
    }
}

// ---------------------------------------------------------------- who may call

#[test]
fn only_a_bridge_validator_attests() {
    new_test_ext().execute_with(|| {
        let order = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        let attestation = Attestation::Order {
            bridge: BASE,
            nonce: 0,
            body: wire::encode_order(&order).try_into().unwrap(),
        };
        // An attestation comes unsigned, signed by a bridge key.
        let signature = sign_as(
            0,
            &attestation_digest(HUB_DOMAIN, Rails::genesis_hash(), &attestation),
        );
        for origin in [RuntimeOrigin::signed(ALICE), RuntimeOrigin::root()] {
            assert_noop!(
                Rails::attest(origin, attestation.clone(), signature),
                DispatchError::BadOrigin
            );
        }
        // A key that is not a bridge validator's.
        assert_noop!(
            attest(1, attestation.clone()),
            Error::<Test>::InvalidAttestation
        );
        // A signature over something else.
        let mut forged = signature;
        forged[10] ^= 1;
        assert!(Rails::attest(RuntimeOrigin::none(), attestation.clone(), forged).is_err());
        // The validator's word settles the order; it cannot give it twice.
        assert_ok!(attest(0, attestation.clone()));
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(UNIT));
        assert_noop!(attest(0, attestation), Error::<Test>::InvalidAttestation);
    });
}

#[test]
fn orders_settle_only_when_the_threshold_agrees_on_them() {
    new_test_ext().execute_with(|| {
        for index in 1..3 {
            assert_ok!(Rails::add_bridge_authority(
                RuntimeOrigin::root(),
                validator(index)
            ));
        }
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 2));
        let honest = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        let mut forged = honest.clone();
        forged.destination = Destination::NativeTusd { to: BOB };
        forged.amount = 1_000 * UNIT;
        let attestation = |order: &Order<AccountId>| Attestation::Order {
            bridge: BASE,
            nonce: 0,
            body: wire::encode_order(order).try_into().unwrap(),
        };
        // One validator claims an order that the portal never took: it waits alone.
        assert_ok!(attest(2, attestation(&forged)));
        assert_ok!(attest(0, attestation(&honest)));
        assert_eq!(NextOrder::<Test>::get(BASE), 0);
        // The second vote for the honest order settles it; the forged one never counts.
        assert_ok!(attest(1, attestation(&honest)));
        assert_eq!(NextOrder::<Test>::get(BASE), 1);
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(UNIT));
        assert_eq!(Tusd::balance(&BOB), TusdBalance::from(0));
        assert_invariants();
    });
}

/// A vote is the validator's, by its address: removing a validator before it moves no
/// vote to another, and the removed validator's vote no longer counts.
/// The ML-DSA-65 key of validator `index`, and its signature of `attestation`.
fn pq_key(index: u8) -> crate::PqKey {
    subtensor_hashed::mldsa::public_key_from_seed(&[index.saturating_add(0x40); 32]).unwrap()
}

fn pq_sign(index: u8, attestation: &Attestation) -> crate::PqSignature {
    let signature = subtensor_hashed::mldsa::sign_message(
        &[index.saturating_add(0x40); 32],
        &crate::transport::pq_attestation_message(HUB_DOMAIN, Rails::genesis_hash(), attestation),
        crate::transport::PQ_ATTESTATION_CONTEXT,
        &[7; 32],
    )
    .unwrap();
    signature.to_vec().try_into().unwrap()
}

/// The hub takes secp256k1 attestations until the admin asks for more. It asks for
/// post-quantum signatures only once every validator has a key, and a validator keeps
/// its key while they are asked for. Under each policy only its proofs pass.
#[test]
fn the_attestation_policy_moves_from_secp256k1_to_post_quantum_signatures() {
    new_test_ext().execute_with(|| {
        use crate::{AttestationPolicy as Policy, AttestationProof as Proof};
        let attestation = Attestation::Delivered {
            bridge: BASE,
            nonce: 0,
        };
        let secp = sign_as(
            0,
            &attestation_digest(HUB_DOMAIN, Rails::genesis_hash(), &attestation),
        );
        let pq = pq_sign(0, &attestation);
        let only_secp = Proof::Secp256k1(secp);
        let only_pq = Proof::MlDsa65 {
            validator: validator(0),
            signature: pq.clone(),
        };
        let hybrid = Proof::Hybrid {
            secp,
            pq: pq.clone(),
        };
        let prover = |proof: &Proof| Rails::prover(&attestation, proof);

        assert_eq!(crate::AttestationPolicyOf::<Test>::get(), Policy::SecpOnly);
        assert_eq!(prover(&only_secp), Some(validator(0)));
        // No key yet: nothing post-quantum passes, and no policy asks for it.
        assert_eq!(prover(&hybrid), None);
        assert_noop!(
            Rails::set_attestation_policy(RuntimeOrigin::root(), Policy::Hybrid),
            Error::<Test>::PqKeyMissing
        );

        assert_ok!(Rails::set_pq_key(
            RuntimeOrigin::root(),
            validator(0),
            Some(Box::new(pq_key(0)))
        ));
        assert_eq!(prover(&hybrid), Some(validator(0)));
        assert_eq!(prover(&only_pq), None);
        // A post-quantum signature of something else does not pass.
        let other = Attestation::Delivered {
            bridge: BASE,
            nonce: 1,
        };
        let forged = Proof::Hybrid {
            secp,
            pq: pq_sign(0, &other),
        };
        assert_eq!(prover(&forged), None);

        assert_ok!(Rails::set_attestation_policy(
            RuntimeOrigin::root(),
            Policy::Hybrid
        ));
        assert_eq!(prover(&only_secp), None);
        assert_eq!(prover(&only_pq), None);
        assert_eq!(prover(&hybrid), Some(validator(0)));
        // A validator without a key cannot join, and a validator keeps its key.
        assert_noop!(
            Rails::add_bridge_authority(RuntimeOrigin::root(), validator(1)),
            Error::<Test>::PqKeyMissing
        );
        assert_noop!(
            Rails::set_pq_key(RuntimeOrigin::root(), validator(0), None),
            Error::<Test>::PqKeyMissing
        );
        // The secp256k1 call is refused now.
        assert_noop!(
            attest(0, attestation.clone()),
            Error::<Test>::InvalidAttestation
        );

        assert_ok!(Rails::set_attestation_policy(
            RuntimeOrigin::root(),
            Policy::PqOnly
        ));
        assert_eq!(prover(&only_secp), None);
        assert_eq!(prover(&only_pq), Some(validator(0)));
        assert_eq!(prover(&hybrid), Some(validator(0)));
        assert_eq!(
            prover(&Proof::MlDsa65 {
                validator: validator(1),
                signature: pq,
            }),
            None
        );
    });
}

/// Under the hybrid policy an order settles with hybrid proofs, by the call that takes
/// them.
#[test]
fn an_order_settles_on_hybrid_attestations() {
    new_test_ext().execute_with(|| {
        assert_ok!(Rails::set_pq_key(
            RuntimeOrigin::root(),
            validator(0),
            Some(Box::new(pq_key(0)))
        ));
        assert_ok!(Rails::set_attestation_policy(
            RuntimeOrigin::root(),
            crate::AttestationPolicy::Hybrid
        ));
        let paid = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        let attestation = Attestation::Order {
            bridge: BASE,
            nonce: 0,
            body: wire::encode_order(&paid).try_into().unwrap(),
        };
        let proof = crate::AttestationProof::Hybrid {
            secp: sign_as(
                0,
                &attestation_digest(HUB_DOMAIN, Rails::genesis_hash(), &attestation),
            ),
            pq: pq_sign(0, &attestation),
        };
        assert_ok!(Rails::attest_with_proof(
            RuntimeOrigin::none(),
            attestation,
            Box::new(proof)
        ));
        assert_eq!(NextOrder::<Test>::get(BASE), 1);
    });
}

#[test]
fn a_removed_validators_vote_does_not_count_and_moves_to_nobody() {
    new_test_ext().execute_with(|| {
        for index in 1..4 {
            assert_ok!(Rails::add_bridge_authority(
                RuntimeOrigin::root(),
                validator(index)
            ));
        }
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 3));
        let honest = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        let attestation = Attestation::Order {
            bridge: BASE,
            nonce: 0,
            body: wire::encode_order(&honest).try_into().unwrap(),
        };
        // Validators 0 and 1 vote. Then 0 is removed: 1, 2 and 3 move down one place.
        assert_ok!(attest(0, attestation.clone()));
        assert_ok!(attest(1, attestation.clone()));
        assert_ok!(Rails::remove_bridge_authority(
            RuntimeOrigin::root(),
            validator(0)
        ));
        assert_eq!(NextOrder::<Test>::get(BASE), 0);
        // Validator 2, now in the place that 1 had, still votes; validator 1 cannot vote
        // twice.
        assert!(attest(1, attestation.clone()).is_err());
        assert_ok!(attest(2, attestation.clone()));
        // Two votes of the set in force, with a threshold of three: it waits.
        assert_eq!(NextOrder::<Test>::get(BASE), 0);
        assert_ok!(attest(3, attestation));
        assert_eq!(NextOrder::<Test>::get(BASE), 1);
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(UNIT));
        assert_invariants();
    });
}

/// Lowering the threshold settles an order that already has the votes it now needs.
#[test]
fn a_lower_threshold_releases_an_order_that_waits() {
    new_test_ext().execute_with(|| {
        for index in 1..3 {
            assert_ok!(Rails::add_bridge_authority(
                RuntimeOrigin::root(),
                validator(index)
            ));
        }
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 3));
        let honest = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        let attestation = Attestation::Order {
            bridge: BASE,
            nonce: 0,
            body: wire::encode_order(&honest).try_into().unwrap(),
        };
        assert_ok!(attest(0, attestation.clone()));
        assert_ok!(attest(1, attestation));
        assert!(crate::ReadyOrders::<Test>::get(BASE, 0).is_none());
        // Validator 2 is gone for good: root lowers the threshold to two.
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 2));
        assert!(crate::ReadyOrders::<Test>::get(BASE, 0).is_some());
        Rails::on_idle(1, Weight::MAX);
        assert_eq!(NextOrder::<Test>::get(BASE), 1);
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(UNIT));
    });
}

/// The hub reports the totals of sTAO to at most `MAX_TAO_BRIDGES` bridges, so it lists
/// the token on no more.
#[test]
fn stao_is_registered_on_no_more_bridges_than_the_totals_reach() {
    new_test_ext().execute_with(|| {
        crate::Tokens::<Test>::remove(BASE, SpokeAsset::Tao);
        let info = crate::TokenInfo {
            address: wallet(),
            name: Default::default(),
            symbol: Default::default(),
        };
        for bridge in 0..crate::MAX_TAO_BRIDGES {
            crate::Tokens::<Test>::insert(1_000 + bridge, SpokeAsset::Tao, info.clone());
        }
        assert_noop!(
            Rails::register_token(RuntimeOrigin::root(), BASE, SpokeAsset::Tao, wallet()),
            Error::<Test>::TooManyTaoBridges
        );
        crate::Tokens::<Test>::remove(1_000, SpokeAsset::Tao);
        assert_ok!(Rails::register_token(
            RuntimeOrigin::root(),
            BASE,
            SpokeAsset::Tao,
            wallet()
        ));
    });
}

/// A skipped order leaves nothing behind: its votes, voters and bodies go with it.
#[test]
fn a_skipped_order_leaves_no_votes_behind() {
    new_test_ext().execute_with(|| {
        assert_ok!(Rails::add_bridge_authority(
            RuntimeOrigin::root(),
            validator(1)
        ));
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 2));
        let one = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        assert_ok!(attest(
            0,
            Attestation::Order {
                bridge: BASE,
                nonce: 0,
                body: wire::encode_order(&one).try_into().unwrap(),
            }
        ));
        assert_eq!(crate::OrderVotes::<Test>::iter_prefix((BASE, 0)).count(), 1);
        assert_ok!(Rails::skip_order(RuntimeOrigin::root(), BASE, 0));
        assert_eq!(crate::OrderVotes::<Test>::iter_prefix((BASE, 0)).count(), 0);
        assert_eq!(
            crate::OrderBodies::<Test>::iter_prefix((BASE, 0)).count(),
            0
        );
        assert!(crate::OrderVoters::<Test>::get(BASE, 0).is_empty());
        assert!(crate::ReadyOrders::<Test>::get(BASE, 0).is_none());
    });
}

/// The last validator stays: no set would sign the message that removes it.
#[test]
fn the_last_validator_cannot_be_removed() {
    new_test_ext().execute_with(|| {
        assert_eq!(crate::BridgeAuthorities::<Test>::get().len(), 1);
        assert_noop!(
            Rails::remove_bridge_authority(RuntimeOrigin::root(), validator(0)),
            Error::<Test>::LastAuthority
        );
    });
}

/// No set of validators gives way to an empty one: the portals would refuse its change.
#[test]
fn a_set_does_not_give_way_to_an_empty_one() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            Rails::change_authorities(Default::default(), 0),
            Error::<Test>::InvalidThreshold
        );
    });
}

#[test]
fn orders_come_only_from_a_started_bridge() {
    new_test_ext().execute_with(|| {
        let order = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        assert_ok!(Tusd::set_bridge_enabled(
            RuntimeOrigin::signed(GUARDIAN),
            BASE,
            false
        ));
        assert_not_settled!(execute(order.clone()), Error::<Test>::InvalidAttestation);
        assert_ok!(Tusd::set_bridge_enabled(RuntimeOrigin::root(), BASE, true));
        assert_ok!(execute(order));
    });
}

#[test]
fn each_order_settles_once_and_in_sequence() {
    new_test_ext().execute_with(|| {
        let first = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        let mut second = first.clone();
        second.nonce = 1;
        // The second waits for the first.
        assert_not_settled!(execute(second.clone()), Error::<Test>::OrderOutOfSequence);
        assert_eq!(NextOrder::<Test>::get(BASE), 0);
        assert_ok!(execute(first.clone()));
        // The first cannot go twice.
        assert!(execute(first).is_err());
        // The second, attested before, settles as soon as the hub has room for it.
        Rails::on_idle(System::block_number(), frame_support::weights::Weight::MAX);
        assert_eq!(NextOrder::<Test>::get(BASE), 2);
        assert!(execute(second).is_err());
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(2 * UNIT));
        // Bridges count on their own.
        assert_eq!(NextOrder::<Test>::get(ETHEREUM), 0);
        let from_ethereum = Order {
            nonce: 0,
            ..order(
                SpokeAsset::Stable,
                UNIT,
                Destination::NativeTusd { to: BOB },
            )
        };
        assert_ok!(execute_on(ETHEREUM, from_ethereum));
        assert_eq!(outstanding(ETHEREUM), UNIT);
        assert_invariants();
    });
}

#[test]
fn guardian_pauses_and_only_admin_resumes() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            Rails::set_paused(RuntimeOrigin::signed(ALICE), true),
            DispatchError::BadOrigin
        );
        assert_ok!(Rails::set_paused(RuntimeOrigin::signed(GUARDIAN), true));
        assert!(Paused::<Test>::get());

        // A paused hub settles nothing. The validators' word on an order stays, and the
        // hub settles it once it resumes.
        let order = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        assert_not_settled!(execute(order.clone()), Error::<Test>::Paused);
        fund_tusd(ALICE, 10 * UNIT);
        assert_noop!(
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tusd,
                UNIT,
                Destination::Stable {
                    to: wallet(),
                    coin: 0
                },
                0
            ),
            Error::<Test>::Paused
        );

        assert_noop!(
            Rails::set_paused(RuntimeOrigin::signed(GUARDIAN), false),
            DispatchError::BadOrigin
        );
        assert_ok!(Rails::set_paused(RuntimeOrigin::root(), false));
        assert_ok!(execute(order));
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(11 * UNIT));
    });
}

#[test]
fn guardian_also_pauses_the_pool_and_disables_bridges() {
    new_test_ext().execute_with(|| {
        assert_ok!(Pool::set_enabled(RuntimeOrigin::signed(GUARDIAN), false));
        assert_noop!(
            Pool::set_enabled(RuntimeOrigin::signed(GUARDIAN), true),
            DispatchError::BadOrigin
        );
        assert_ok!(Tusd::set_bridge_enabled(
            RuntimeOrigin::signed(GUARDIAN),
            BASE,
            false
        ));
        // A removed guardian has no power left.
        assert_ok!(Rails::set_guardian(RuntimeOrigin::root(), None));
        assert_noop!(
            Tusd::set_bridge_enabled(RuntimeOrigin::signed(GUARDIAN), ETHEREUM, false),
            DispatchError::BadOrigin
        );
    });
}

#[test]
fn settings_are_admin_only() {
    new_test_ext().execute_with(|| {
        add_subnet(CHUTES, "Chutes");
        let signed = || RuntimeOrigin::signed(GUARDIAN);
        for call in [
            Rails::add_bridge_authority(signed(), validator(1)),
            Rails::remove_bridge_authority(signed(), validator(0)),
            Rails::set_bridge_threshold(signed(), 1),
            Rails::start(signed(), crate::StartTarget::All),
            Rails::set_chain_confirmations(signed(), BASE_CHAIN, crate::Confirmations::Finalized),
            Rails::set_bridge_mailbox(signed(), BASE, wallet()),
        ] {
            assert_noop!(call, DispatchError::BadOrigin);
        }
        assert_noop!(
            Rails::set_guardian(signed(), Some(ALICE)),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Rails::register_token(signed(), BASE, SpokeAsset::Tao, wallet()),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Rails::set_tao_cap(signed(), BASE, TaoBalance::from(1)),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Rails::open_market(signed(), netuid(CHUTES), UNIT.into()),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Rails::list_market(signed(), netuid(CHUTES), BASE, wallet()),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Rails::set_market_cap(signed(), netuid(CHUTES), UNIT.into()),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Rails::skip_order(signed(), BASE, 0),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Rails::set_max_order_slots(signed(), BASE, 1),
            DispatchError::BadOrigin
        );
    });
}

// ---------------------------------------------------------------- stablecoin in

#[test]
fn stablecoin_arrives_as_tusd_at_an_account() {
    new_test_ext().execute_with(|| {
        let delivered = settled(
            SpokeAsset::Stable,
            250 * UNIT,
            Destination::NativeTusd { to: ALICE },
        );

        assert_eq!(delivered, 250 * UNIT);
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(250 * UNIT));
        assert_eq!(outstanding(BASE), 250 * UNIT);
        assert!(outbox().is_empty(), "nothing is paid out on the spoke");
        System::assert_has_event(
            Event::OrderSettled {
                bridge: BASE,
                nonce: 0,
                payer: payer(),
                source: SpokeAsset::Stable,
                amount: 250 * UNIT,
                destination: Destination::NativeTusd { to: ALICE },
                amount_out: 250 * UNIT,
            }
            .into(),
        );
        assert_invariants();
    });
}

#[test]
fn stablecoin_arrives_as_tao_at_an_account() {
    new_test_ext().execute_with(|| {
        let quoted: u64 = Pool::quote_tusd_for_tao((4_000 * UNIT).into())
            .unwrap()
            .into();

        let delivered = settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::NativeTao { to: ALICE },
        );

        assert_eq!(delivered, quoted);
        assert!(delivered > 9 * UNIT && delivered < 10 * UNIT);
        assert_eq!(Balances::free_balance(ALICE), TaoBalance::from(delivered));
        // The dollars are in the pool now, still outstanding at the bridge.
        assert_eq!(outstanding(BASE), 4_000 * UNIT);
        assert_eq!(Pool::reserves().tusd, 4_004_000 * UNIT);
        assert_invariants();
    });
}

#[test]
fn stablecoin_buys_canonical_tao_staked_on_root() {
    new_test_ext().execute_with(|| {
        let delivered = settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Tao { to: wallet() },
        );

        // The TAO vault staked all but the existential deposit at its own hotkey, which
        // it opened, and the shares are what it staked.
        let vault = Rails::tao_vault();
        assert_eq!(TaoIndexOwner::get(), Some(vault.clone()));
        let staked: u64 = MockStaking::root_staked(&vault, &Rails::tao_hotkey()).into();
        assert_eq!(Rails::tao_holdings(), (staked, 0));
        assert_eq!(delivered, staked);
        assert_eq!(TaoShares::<Test>::get(), delivered);
        assert_eq!(TaoSupply::<Test>::get(BASE), TaoBalance::from(delivered));
        assert_eq!(Rails::tao_rate(), RATE_SCALE);
        assert_eq!(
            outbox(),
            vec![Outbound {
                bridge: BASE,
                nonce: 0,
                message: Message::Credit {
                    asset: SpokeAsset::Tao,
                    to: wallet(),
                    amount: delivered,
                    order: Some(0),
                    refund: false,
                    rate: RATE_SCALE,
                    order_limit: 0,
                    coin: 0,
                },
            }]
        );
        assert_invariants();
    });
}

#[test]
fn canonical_tao_is_capped_per_spoke_and_needs_no_registered_token() {
    new_test_ext().execute_with(|| {
        assert_ok!(Rails::set_tao_cap(
            RuntimeOrigin::root(),
            BASE,
            (5 * UNIT).into()
        ));
        assert_eq!(
            refunded(
                SpokeAsset::Stable,
                4_000 * UNIT,
                Destination::Tao { to: wallet() }
            ),
            Error::<Test>::TaoCapExceeded.into()
        );
        assert_eq!(TaoCap::<Test>::get(BASE), TaoBalance::from(5 * UNIT));
        settled(
            SpokeAsset::Stable,
            1_000 * UNIT,
            Destination::Tao { to: wallet() },
        );

        // Ethereum has no entry for sTAO in the registry, which an order does not need,
        // and no cap yet: nothing is minted there.
        let mut order = order(
            SpokeAsset::Stable,
            1_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        order.nonce = 0;
        assert_ok!(execute_on(ETHEREUM, order));
        assert_eq!(
            Receipts::<Test>::get(ETHEREUM, 0).unwrap().outcome,
            Outcome::Refunded {
                error: Error::<Test>::TaoCapExceeded.into()
            }
        );
        assert_eq!(outstanding(ETHEREUM), 0);
        assert_invariants();
    });
}

// ---------------------------------------------------------------- canonical TAO back

#[test]
fn canonical_tao_sells_for_the_stablecoin() {
    new_test_ext().execute_with(|| {
        let bought = settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        flush();
        let quoted: u64 = Pool::quote_tao_for_tusd(bought.into()).unwrap().into();

        // The holder burns the token on Base and asks for dollars.
        let paid = settled(
            SpokeAsset::Tao,
            bought,
            Destination::Stable {
                to: wallet(),
                coin: 0,
            },
        );

        // She is paid whole units of the stablecoin: one is a thousand of the hub's units.
        assert_eq!(paid, quoted - quoted % 1_000);
        // Two fees of 0.3% and the price moved by her own trades.
        assert!(paid > 3_970 * UNIT && paid < 3_980 * UNIT);
        assert_eq!(TaoSupply::<Test>::get(BASE), TaoBalance::from(0));
        assert_eq!(
            Balances::free_balance(Rails::reserve_account()),
            TaoBalance::from(0)
        );
        // The bridge burned all the tUSD of the sale, the part below one unit too: the
        // rest of her dollars stayed in the pool.
        assert_eq!(outstanding(BASE), 4_000 * UNIT - quoted);
        assert_eq!(
            flush()[0].message,
            Message::Credit {
                asset: SpokeAsset::Stable,
                to: wallet(),
                amount: paid,
                order: Some(1),
                refund: false,
                rate: 0,
                order_limit: 0,
                coin: 0,
            }
        );
        assert_invariants();
    });
}

#[test]
fn canonical_tao_unwraps_to_an_account() {
    new_test_ext().execute_with(|| {
        let bought = settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        let unwrapped = settled(
            SpokeAsset::Tao,
            bought,
            Destination::NativeTao { to: ALICE },
        );
        assert_eq!(unwrapped, bought);
        assert_eq!(Balances::free_balance(ALICE), TaoBalance::from(bought));
        assert_eq!(TaoSupply::<Test>::get(BASE), TaoBalance::from(0));
        assert_invariants();
    });
}

#[test]
fn a_spoke_cannot_redeem_tokens_the_hub_never_let_it_mint() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "Chutes");
        let bought = settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Alpha {
                netuid: netuid(CHUTES),
                to: wallet(),
            },
        );
        let shares = AlphaSupply::<Test>::get(netuid(CHUTES), BASE);
        flush();
        let reserve = Balances::free_balance(Rails::reserve_account());

        // A compromised portal claims burns beyond its supply. Nothing is released and
        // nothing is refunded: there is nothing of the hub's to give back.
        for (source, amount) in [
            (SpokeAsset::Tao, bought + 1),
            (SpokeAsset::Alpha(netuid(CHUTES)), shares + 1),
            (SpokeAsset::Alpha(netuid(LIUM)), 1),
        ] {
            let outcome = settle(
                source,
                amount,
                Destination::Stable {
                    to: wallet(),
                    coin: 0,
                },
            );
            assert_eq!(
                outcome,
                Outcome::Rejected {
                    error: Error::<Test>::Unbacked.into()
                }
            );
        }
        assert!(outbox().is_empty());
        assert_eq!(Balances::free_balance(Rails::reserve_account()), reserve);
        assert_eq!(AlphaSupply::<Test>::get(netuid(CHUTES), BASE), shares);
        // Ethereum minted none, so it redeems none of Base's.
        let from_ethereum = Order {
            nonce: 0,
            ..order(
                SpokeAsset::Tao,
                1,
                Destination::Stable {
                    to: wallet(),
                    coin: 0,
                },
            )
        };
        assert_ok!(execute_on(ETHEREUM, from_ethereum));
        assert!(matches!(
            Receipts::<Test>::get(ETHEREUM, 0).unwrap().outcome,
            Outcome::Rejected { .. }
        ));
        assert_invariants();
    });
}

#[test]
fn a_sale_of_canonical_tao_pays_from_what_is_idle_then_unstakes() {
    new_test_ext().execute_with(|| {
        let bought = settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        flush();
        let vault = Rails::tao_vault();
        let hotkey = Rails::tao_hotkey();
        // TAO given to the vault waits there, idle, and is worth something to the shares.
        let gift = MIN_ROOT_STAKE / 2;
        fund_tao(ALICE, UNIT);
        assert_ok!(Balances::transfer_allow_death(
            RuntimeOrigin::signed(ALICE),
            vault.clone(),
            gift.into()
        ));
        let (staked, idle) = Rails::tao_holdings();
        assert_eq!(idle, gift);

        // A sale smaller than what is idle unstakes nothing.
        let small = gift / 4;
        let paid = settled(SpokeAsset::Tao, small, Destination::NativeTao { to: BOB });
        assert!(paid >= small);
        assert_eq!(Rails::tao_holdings().0, staked);

        // The rest unstakes. They are the last shares: they are paid all that the vault
        // holds, at least what they are worth.
        let rest = bought - small;
        let (staked, idle) = Rails::tao_holdings();
        let worth = staked + idle;
        assert!(
            worth >= alpha_for_shares(rest, Rails::tao_index(), TaoShares::<Test>::get()).unwrap()
        );
        let before = Balances::free_balance(BOB);
        assert_eq!(
            settled(SpokeAsset::Tao, rest, Destination::NativeTao { to: BOB }),
            worth
        );
        assert_eq!(
            Balances::free_balance(BOB),
            before + TaoBalance::from(worth)
        );
        assert_eq!(TaoShares::<Test>::get(), 0);
        assert_eq!(TaoSupply::<Test>::get(BASE), TaoBalance::from(0));
        let left: u64 = MockStaking::root_staked(&vault, &hotkey).into();
        assert!(left < MIN_ROOT_STAKE);
        assert_invariants();
    });
}

/// The sale of the last shares of canonical TAO takes all that the vault holds: what the
/// virtual shares would divide and what a harvest still locks. Nothing is left behind for
/// the next buyer, who buys into an empty vault at one TAO a share.
#[test]
fn the_last_sale_of_canonical_tao_takes_all_the_vault_holds() {
    new_test_ext().execute_with(|| {
        let alice = settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        let bob = settled(
            SpokeAsset::Stable,
            1_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        flush();
        let vault = Rails::tao_vault();
        let hotkey = Rails::tao_hotkey();
        // Root dividends, and the TAO behind them.
        RootEarned::insert((vault.clone(), hotkey.clone()), MIN_HARVEST);
        fund_tao(ROOT_POOL, MIN_HARVEST);
        System::set_block_number(System::block_number() + crate::MIN_TAO_HARVEST_GAP as u64);
        assert_ok!(Rails::harvest_tao(RuntimeOrigin::signed(ALICE)));
        System::set_block_number(System::block_number() + 1);
        assert!(Rails::tao_locked() > 0);

        // A sale that leaves shares behind is paid its part of the index, and no part of
        // what the harvest still locks.
        let worth = alpha_for_shares(alice, Rails::tao_index(), TaoShares::<Test>::get()).unwrap();
        assert_eq!(
            settled(SpokeAsset::Tao, alice, Destination::NativeTao { to: BOB }),
            worth
        );
        assert!(Rails::tao_locked() > 0);

        // The last sale takes the rest, the locked part with it.
        let (staked, idle) = Rails::tao_holdings();
        let all = staked + idle;
        assert!(all > alpha_for_shares(bob, Rails::tao_index(), bob).unwrap() + MIN_ROOT_STAKE);
        let before = Balances::free_balance(account(3));
        assert_eq!(
            settled(
                SpokeAsset::Tao,
                bob,
                Destination::NativeTao { to: account(3) }
            ),
            all
        );
        assert_eq!(
            Balances::free_balance(account(3)),
            before + TaoBalance::from(all)
        );
        assert_eq!(TaoShares::<Test>::get(), 0);
        assert_eq!(Rails::tao_holdings(), (0, 0));
        assert_eq!(Rails::tao_locked(), 0);
        assert_eq!(Rails::tao_index(), 0);
        assert_invariants();

        // The next buyer buys at one TAO a share and finds nothing to share in.
        let tao_before = Rails::tao_holdings();
        let shares = settled(
            SpokeAsset::Stable,
            1_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        let (staked, idle) = Rails::tao_holdings();
        assert_eq!(tao_before, (0, 0));
        assert_eq!(shares, staked + idle);
        assert_eq!(Rails::tao_index(), shares);
        assert_eq!(Rails::tao_rate(), RATE_SCALE);
        System::set_block_number(System::block_number() + u64::from(BasketPeriod::get()));
        assert_eq!(Rails::tao_rate(), RATE_SCALE);
        assert_invariants();
    });
}

#[test]
fn a_harvest_stakes_what_the_vault_earned_and_sends_the_totals() {
    new_test_ext().execute_with(|| {
        let bought = settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        flush();
        let vault = Rails::tao_vault();
        let hotkey = Rails::tao_hotkey();
        let earned = MIN_HARVEST;
        RootEarned::insert((vault.clone(), hotkey.clone()), earned);

        // Not before the least gap after the last harvest.
        assert_noop!(
            Rails::harvest_tao(RuntimeOrigin::signed(ALICE)),
            Error::<Test>::HarvestTooSoon
        );
        System::set_block_number(System::block_number() + crate::MIN_TAO_HARVEST_GAP as u64);
        assert_ok!(Rails::harvest_tao(RuntimeOrigin::signed(ALICE)));
        System::assert_has_event(Event::TaoHarvested { tao: earned.into() }.into());
        assert_noop!(
            Rails::harvest_tao(RuntimeOrigin::signed(ALICE)),
            Error::<Test>::HarvestTooSoon
        );
        // What the harvest brought enters the index over one basket period.
        assert_eq!(Rails::tao_index(), bought);
        let messages = flush();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].bridge, BASE);
        assert_eq!(
            messages[0].message,
            Message::Totals {
                entries: frame_support::BoundedVec::truncate_from(vec![crate::TotalsEntry {
                    asset: SpokeAsset::Tao,
                    stake: u128::from(bought),
                    shares: u128::from(bought),
                }]),
            }
        );
        System::set_block_number(System::block_number() + u64::from(BasketPeriod::get()));
        assert_eq!(Rails::tao_index(), bought + earned);
        assert!(Rails::tao_rate() > RATE_SCALE);

        // A share bought now is worth as much as one bought before.
        let more = settled(
            SpokeAsset::Stable,
            1_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        assert!(more < 1_000 * UNIT);
        assert_invariants();
    });
}

#[test]
fn the_vault_is_harvested_on_idle_once_a_period() {
    new_test_ext().execute_with(|| {
        settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        flush();
        let key = (Rails::tao_vault(), Rails::tao_hotkey());
        RootEarned::insert(key.clone(), MIN_HARVEST);
        // No period: only the call harvests.
        Rails::on_idle(System::block_number(), Weight::MAX);
        assert_eq!(RootEarned::get(key.clone()), MIN_HARVEST);

        assert_noop!(
            Rails::set_tao_harvest_period(RuntimeOrigin::signed(ALICE), 10),
            DispatchError::BadOrigin
        );
        assert_ok!(Rails::set_tao_harvest_period(RuntimeOrigin::root(), 10));
        Rails::on_idle(System::block_number(), Weight::MAX);
        assert_eq!(RootEarned::get(key.clone()), 0);
        assert_eq!(flush().len(), 1);

        // Not again within the period.
        RootEarned::insert(key.clone(), MIN_HARVEST);
        Rails::on_idle(System::block_number(), Weight::MAX);
        assert_eq!(RootEarned::get(key.clone()), MIN_HARVEST);
        System::set_block_number(System::block_number() + 10);
        Rails::on_idle(System::block_number(), Weight::MAX);
        assert_eq!(RootEarned::get(key), 0);
        assert_invariants();
    });
}

/// As for a basket: a claim that uses up what the vault earned and brings less than the
/// least is undone, and the vault is still owed all of it.
#[test]
fn a_harvest_of_the_vault_brings_at_least_the_least_or_changes_nothing() {
    new_test_ext().execute_with(|| {
        let shares = settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        flush();
        let gap = || {
            System::set_block_number(System::block_number() + u64::from(crate::MIN_TAO_HARVEST_GAP))
        };
        let key = (Rails::tao_vault(), Rails::tao_hotkey());
        let holdings = Rails::tao_holdings();
        RootEarned::insert(key.clone(), MIN_HARVEST - 1);
        fund_tao(ROOT_POOL, 10 * UNIT);
        gap();
        let harvested_at = crate::TaoHarvestedAt::<Test>::get();
        let failure = Rails::harvest_tao(RuntimeOrigin::signed(ALICE)).unwrap_err();
        assert_eq!(failure.error, Error::<Test>::HarvestTooSmall.into());
        assert_eq!(RootEarned::get(key.clone()), MIN_HARVEST - 1);
        assert_eq!(Rails::tao_holdings(), holdings);
        assert_eq!(crate::TaoHarvestedAt::<Test>::get(), harvested_at);
        assert!(flush().is_empty());

        // On idle the hub tries once a period, not in every block, until there is enough.
        assert_ok!(Rails::set_tao_harvest_period(RuntimeOrigin::root(), 10));
        Rails::on_idle(System::block_number(), Weight::MAX);
        assert_eq!(RootEarned::get(key.clone()), MIN_HARVEST - 1);
        assert_eq!(
            u64::from(crate::TaoHarvestedAt::<Test>::get()),
            System::block_number()
        );
        RootEarned::insert(key.clone(), MIN_HARVEST);
        System::set_block_number(System::block_number() + 9);
        Rails::on_idle(System::block_number(), Weight::MAX);
        assert_eq!(RootEarned::get(key.clone()), MIN_HARVEST);
        System::set_block_number(System::block_number() + 1);
        Rails::on_idle(System::block_number(), Weight::MAX);
        assert_eq!(RootEarned::get(key.clone()), 0);
        assert_eq!(
            Rails::tao_holdings(),
            (holdings.0 + MIN_HARVEST, holdings.1)
        );

        // A claim that brings nothing and uses up nothing passes.
        gap();
        assert_ok!(Rails::harvest_tao(RuntimeOrigin::signed(ALICE)));

        // A harvest that is refused holds up no sale, the last one included.
        RootEarned::insert(key.clone(), 1);
        gap();
        assert!(Rails::harvest_tao(RuntimeOrigin::signed(ALICE)).is_err());
        settled(
            SpokeAsset::Tao,
            shares,
            Destination::NativeTao { to: ALICE },
        );
        assert_eq!(Rails::tao_holdings(), (0, 0));
        // With nothing staked the vault earns no more, and any size is claimed.
        assert_ok!(Rails::harvest_tao(RuntimeOrigin::signed(ALICE)));
        assert_eq!(RootEarned::get(key), 0);
        assert_invariants();
    });
}

#[test]
fn the_old_reserve_becomes_shares_of_the_vault_once() {
    new_test_ext().execute_with(|| {
        // Canonical TAO of the old kind: one TAO each in the reserve.
        let reserve = Rails::reserve_account();
        fund_tao(reserve.clone(), 50 * UNIT);
        TaoSupply::<Test>::insert(BASE, TaoBalance::from(50 * UNIT));
        assert_invariants();

        assert_noop!(
            Rails::adopt_tao_reserve(RuntimeOrigin::signed(ALICE)),
            DispatchError::BadOrigin
        );
        assert_ok!(Rails::adopt_tao_reserve(RuntimeOrigin::root()));
        assert_eq!(Balances::free_balance(&reserve), TaoBalance::from(0));
        assert_eq!(TaoShares::<Test>::get(), 50 * UNIT);
        let (staked, idle) = Rails::tao_holdings();
        assert_eq!(staked + idle, 50 * UNIT - EXISTENTIAL_DEPOSIT);
        assert_noop!(
            Rails::adopt_tao_reserve(RuntimeOrigin::root()),
            Error::<Test>::TaoReserveAdopted
        );
        assert_invariants();
    });
}

#[test]
fn a_sale_before_any_purchase_adopts_the_old_reserve() {
    new_test_ext().execute_with(|| {
        let reserve = Rails::reserve_account();
        fund_tao(reserve.clone(), 50 * UNIT);
        TaoSupply::<Test>::insert(BASE, TaoBalance::from(50 * UNIT));
        // The first order after the upgrade sells: it finds the reserve in the vault.
        let paid = settled(
            SpokeAsset::Tao,
            10 * UNIT,
            Destination::NativeTao { to: ALICE },
        );
        assert!(paid > 9 * UNIT);
        assert_eq!(TaoShares::<Test>::get(), 40 * UNIT);
        assert_invariants();
    });
}

// ---------------------------------------------------------------- alpha tokens

#[test]
fn opening_a_market_opens_the_index_for_its_vault() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            Rails::open_market(RuntimeOrigin::root(), netuid(CHUTES), UNIT.into()),
            Error::<Test>::SubnetUnknown
        );
        add_subnet(CHUTES, "Chutes");
        assert_ok!(Rails::open_market(
            RuntimeOrigin::root(),
            netuid(CHUTES),
            (500 * UNIT).into()
        ));

        let vault = Rails::alpha_vault();
        assert_eq!(OpenedIndexes::get(netuid(CHUTES)), Some(vault.clone()));
        // One keyless vault for every subnet, off both curves.
        assert_eq!(
            codec::Encode::encode(&vault),
            subtensor_runtime_common::rails::ALPHA_VAULT_ACCOUNT.to_vec()
        );
        assert!(subtensor_runtime_common::rails::is_hub_account(&vault));
        assert_ne!(vault, Rails::hub_account());
        assert_ne!(vault, Rails::reserve_account());
        let market = Markets::<Test>::get(netuid(CHUTES)).unwrap();
        assert_eq!((market.generation, market.shares), (1, 0));
        assert_eq!(market.cap, (500 * UNIT).into());
        assert_noop!(
            Rails::open_market(RuntimeOrigin::root(), netuid(CHUTES), UNIT.into()),
            Error::<Test>::MarketExists
        );

        assert_ok!(Rails::set_market_cap(
            RuntimeOrigin::root(),
            netuid(CHUTES),
            (900 * UNIT).into()
        ));
        assert_eq!(
            Markets::<Test>::get(netuid(CHUTES)).unwrap().cap,
            (900 * UNIT).into()
        );
        assert_noop!(
            Rails::set_market_cap(RuntimeOrigin::root(), netuid(LIUM), UNIT.into()),
            Error::<Test>::MarketUnknown
        );
    });
}

#[test]
fn listing_names_the_token_from_the_subnet_identity() {
    new_test_ext().execute_with(|| {
        add_subnet(LIUM, "lium.io");
        assert_noop!(
            Rails::list_market(RuntimeOrigin::root(), netuid(LIUM), BASE, wallet()),
            Error::<Test>::MarketUnknown
        );
        assert_ok!(Rails::open_market(
            RuntimeOrigin::root(),
            netuid(LIUM),
            UNIT.into()
        ));
        assert_ok!(Rails::list_market(
            RuntimeOrigin::root(),
            netuid(LIUM),
            BASE,
            wallet()
        ));

        let token = TokenInfo {
            address: wallet(),
            name: b"lium.io".to_vec().try_into().unwrap(),
            symbol: b"LIUM".to_vec().try_into().unwrap(),
        };
        assert_eq!(
            Tokens::<Test>::get(BASE, SpokeAsset::Alpha(netuid(LIUM))),
            Some(token.clone())
        );
        // The spoke is told to create exactly that token.
        assert_eq!(
            flush()[0].message,
            Message::RegisterToken {
                netuid: netuid(LIUM),
                token: wallet(),
                name: token.name,
                symbol: token.symbol,
            }
        );
        // Once per spoke; another spoke lists it on its own.
        assert_noop!(
            Rails::list_market(RuntimeOrigin::root(), netuid(LIUM), BASE, wallet()),
            Error::<Test>::MarketExists
        );
        assert_ok!(Rails::list_market(
            RuntimeOrigin::root(),
            netuid(LIUM),
            ETHEREUM,
            wallet()
        ));
        assert_eq!(flush()[0].bridge, ETHEREUM);
    });
}

// ---------------------------------------------------------------- what cannot be paid

#[test]
fn an_order_for_the_zero_address_is_refunded_to_its_payer() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "Chutes");
        add_service(CHUTES, SERVICE);
        let nobody = H160::zero();
        // A token cannot be minted to the zero address: the hub must not settle these.
        for destination in [
            Destination::Tao { to: nobody },
            Destination::Alpha {
                netuid: netuid(CHUTES),
                to: nobody,
            },
            Destination::Credits {
                netuid: netuid(CHUTES),
                service: SERVICE,
                beneficiary: nobody,
            },
        ] {
            assert_eq!(
                refunded(SpokeAsset::Stable, 100 * UNIT, destination),
                Error::<Test>::InvalidRoute.into()
            );
        }
        // Nothing was minted, staked or reserved for them.
        assert_eq!(outstanding(BASE), 0);
        assert_eq!(Markets::<Test>::get(netuid(CHUTES)).unwrap().shares, 0);
        assert_invariants();
    });
}

#[test]
fn an_exit_to_the_zero_address_fails() {
    new_test_ext().execute_with(|| {
        fund_tao(ALICE, 10 * UNIT);
        assert_noop!(
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tao,
                UNIT,
                Destination::Stable {
                    to: H160::zero(),
                    coin: 0
                },
                0
            ),
            Error::<Test>::InvalidRoute
        );
    });
}

#[test]
fn the_stablecoin_minimum_counts_what_the_spoke_can_pay() {
    new_test_ext().execute_with(|| {
        // An exit pays the bridge's reserve for its message, in TAO.
        fund_tao(ALICE, UNIT);
        // One unit of USDC is 1,000 of the hub's units.
        settled(
            SpokeAsset::Stable,
            500 * UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        let pay = |amount: u64, min_out: u64| {
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tusd,
                amount,
                Destination::Stable {
                    to: wallet(),
                    coin: 0,
                },
                min_out,
            )
        };

        // 2.000000999 tUSD pays 2.000000 USDC. A minimum above that is not met, though
        // the tUSD itself is more.
        assert_noop!(
            pay(2 * UNIT + 999, 2 * UNIT + 1),
            Error::<Test>::SlippageExceeded
        );
        // Less than one unit of the stablecoin would pay nothing. tUSD does not move in
        // amounts that small (its minimum balance is far above one unit), so such a
        // payment stops before the hub's own check for a payout of nothing.
        assert_noop!(pay(999, 0), pallet_tusd::Error::<Test>::BelowMinimumBalance);

        assert_ok!(pay(2 * UNIT + 999, 2 * UNIT));
        // The spoke is told to pay whole units. All of the tUSD is burned: the part
        // below one unit stays in the vault as the stablecoin.
        assert_eq!(
            flush()[0].message,
            Message::Credit {
                asset: SpokeAsset::Stable,
                to: wallet(),
                amount: 2 * UNIT,
                order: None,
                refund: false,
                rate: 0,
                order_limit: 0,
                coin: 0,
            }
        );
        assert_eq!(outstanding(BASE), 500 * UNIT - (2 * UNIT + 999));
        assert_invariants();
    });
}

// ---------------------------------------------------------------- order slots

/// The order slots of `bridge` that are out.
fn slots(bridge: u32) -> u64 {
    Rails::order_slots(bridge)
}

fn order_limit(bridge: u32) -> u64 {
    OrderLimit::<Test>::get(bridge)
}

/// Bob has the hub send the portal of `bridge` its order limit.
fn grant_slots(bridge: u32) -> sp_runtime::DispatchResult {
    Rails::grant_slots(RuntimeOrigin::signed(BOB), bridge)
}

#[test]
fn the_hub_gives_slots_only_as_far_as_its_queue_has_room() {
    new_test_ext().execute_with(|| {
        // No slots before the admin allows them.
        assert_noop!(grant_slots(BASE), Error::<Test>::NoSlotsToGrant);
        assert_ok!(Rails::set_max_order_slots(RuntimeOrigin::root(), BASE, 5));
        // Granting costs nothing: the hub pays no transport.
        assert_ok!(grant_slots(BASE));
        assert_eq!(order_limit(BASE), 5);
        assert_eq!(
            outbox().last().unwrap().message,
            Message::OrderLimit { limit: 5 }
        );
        // The portal has all it may have: nothing new to say.
        assert_noop!(grant_slots(BASE), Error::<Test>::NoSlotsToGrant);
        // The queue fills: five slots out and the limit's message leave two places.
        for _ in 0..2 {
            assert_ok!(Rails::send_bridge_limits(RuntimeOrigin::root(), BASE, None));
        }
        assert_eq!(
            u64::from(Pending::<Test>::get(BASE)) + slots(BASE),
            MAX_OUTBOX as u64
        );
        // Orders use slots, and their answers take the places that the slots kept.
        for _ in 0..5 {
            settled(
                SpokeAsset::Stable,
                40 * UNIT,
                Destination::Tao { to: wallet() },
            );
        }
        assert_eq!(slots(BASE), 0);
        // The hub gives slots again as the queue drains, never more than it has room for.
        assert_noop!(grant_slots(BASE), Error::<Test>::NoSlotsToGrant);
        flush();
        assert_ok!(grant_slots(BASE));
        assert_eq!(slots(BASE), 5);
        assert_eq!(order_limit(BASE), 10);
        assert_invariants();
    });
}

#[test]
fn a_full_queue_stops_the_bridge_until_messages_are_delivered() {
    new_test_ext().execute_with(|| {
        for _ in 0..MAX_OUTBOX {
            settled(
                SpokeAsset::Stable,
                40 * UNIT,
                Destination::Tao { to: wallet() },
            );
        }
        let waiting = order(
            SpokeAsset::Stable,
            40 * UNIT,
            Destination::Tao { to: wallet() },
        );
        assert_not_settled!(execute(waiting.clone()), Error::<Test>::OutboxFull);
        fund_tusd(ALICE, 100 * UNIT);
        assert_noop!(
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tusd,
                UNIT,
                Destination::Stable {
                    to: wallet(),
                    coin: 0
                },
                0
            ),
            Error::<Test>::OutboxFull
        );
        // Signatures alone free nothing: a message leaves the queue once the validators
        // saw it delivered.
        assert_ok!(sign_message(0, BASE, 0));
        assert_not_settled!(execute(waiting.clone()), Error::<Test>::OutboxFull);
        assert_ok!(attest(
            0,
            Attestation::Delivered {
                bridge: BASE,
                nonce: 0
            }
        ));
        assert!(Outbox::<Test>::get(BASE, 0).is_none());
        // The waiting order goes at once, with no new word from the validators.
        Rails::on_idle(System::block_number(), frame_support::weights::Weight::MAX);
        assert_eq!(NextOrder::<Test>::get(BASE), waiting.nonce + 1);
        assert_invariants();
    });
}

// ---------------------------------------------------------------- credits

pub(crate) fn credits(service: AccountId) -> Destination<AccountId> {
    Destination::Credits {
        netuid: netuid(LIUM),
        service,
        beneficiary: wallet(),
    }
}

#[test]
fn stablecoin_buys_service_credits_for_an_address() {
    new_test_ext().execute_with(|| {
        add_subnet(LIUM, "lium.io");
        add_service(LIUM, SERVICE);
        keep_vault_alive(LIUM);
        let tao: u64 = Pool::quote_tusd_for_tao((100 * UNIT).into())
            .unwrap()
            .into();

        let gamma = settled(SpokeAsset::Stable, 100 * UNIT, credits(SERVICE));

        // A hundred dollars buy a little under a hundred dollars of credit: the pool's fee
        // and the price impact are the difference.
        assert!(gamma > 99 * UNIT && gamma < 100 * UNIT, "{gamma}");
        assert_eq!(
            Spent::get((netuid(LIUM), SERVICE, on_base(wallet()))),
            gamma
        );
        // Nothing is paid out anywhere: the credit is spent.
        assert!(outbox().is_empty());
        assert_eq!(
            Balances::free_balance(SUBNET_POOL),
            TaoBalance::from(UNIT + tao)
        );
        // The service is told who paid: the address on the chain of the order's bridge,
        // and the order.
        assert_eq!(
            Payments::get(),
            vec![(on_base(wallet()), OriginChain::Evm(8453), 0)]
        );
        System::assert_has_event(
            Event::CreditsPurchased {
                bridge: BASE,
                nonce: Some(0),
                payer: on_base(wallet()),
                netuid: netuid(LIUM),
                service: SERVICE,
                tao: tao.into(),
                alpha_burned: (tao * ALPHA_PER_TAO).into(),
                gamma: gamma.into(),
            }
            .into(),
        );
        assert_invariants();
    });
}

#[test]
fn credits_are_valued_at_the_pool_price_over_time_when_it_is_lower() {
    new_test_ext().execute_with(|| {
        add_subnet(LIUM, "lium.io");
        add_service(LIUM, SERVICE);
        keep_vault_alive(LIUM);
        // Someone sells TAO into the pool and holds its price a fifth below the oracle.
        push_price_a_fifth_down(BOB);
        System::set_block_number(System::block_number() + 3 * u64::from(TWAP_PERIOD));
        let twap = Pool::twap_price().unwrap();
        assert!(twap < ORACLE_PRICE * 81 / 100 && twap > ORACLE_PRICE * 79 / 100);
        let tao: u64 = Pool::quote_tusd_for_tao((100 * UNIT).into())
            .unwrap()
            .into();

        let gamma = settled(SpokeAsset::Stable, 100 * UNIT, credits(SERVICE));

        // The cheap pool sold more TAO for the dollars, but each TAO counts at the pool's
        // price, not the oracle's: a hundred dollars still buy under a hundred of credit.
        assert_eq!(
            gamma,
            (u128::from(tao) * u128::from(twap) / u128::from(UNIT)) as u64
        );
        assert!(gamma < 100 * UNIT, "{gamma}");
        assert!(
            u128::from(tao) * u128::from(ORACLE_PRICE) / u128::from(UNIT) > 120 * u128::from(UNIT)
        );
        assert_invariants();
    });
}

#[test]
fn credits_need_an_established_pool_price() {
    new_test_ext().execute_with(|| {
        add_subnet(LIUM, "lium.io");
        add_service(LIUM, SERVICE);
        // A pool without a full period of history, as right after its first deposit.
        pallet_liquidity_book::Accumulator::<Test>::mutate(|accumulator| {
            let now = System::block_number() as u32;
            accumulator.updated_at = now;
            accumulator.reference = (now, accumulator.cumulative);
            accumulator.checkpoint = (now, accumulator.cumulative);
        });
        assert_eq!(Pool::twap_price(), None);
        assert_eq!(
            refunded(SpokeAsset::Stable, 100 * UNIT, credits(SERVICE)),
            Error::<Test>::TwapUnavailable.into()
        );
        assert_eq!(Spent::iter().count(), 0);
        assert_invariants();
    });
}

#[test]
fn credits_that_cannot_be_spent_are_refunded_in_full() {
    new_test_ext().execute_with(|| {
        add_subnet(LIUM, "lium.io");
        add_service(LIUM, SERVICE);
        let pool = Pool::reserves();

        // A service that does not exist.
        assert_eq!(
            refunded(SpokeAsset::Stable, 100 * UNIT, credits(STRANGER)),
            NO_SERVICE
        );
        // Less credit than the payer accepts.
        let mut order = order(SpokeAsset::Stable, 100 * UNIT, credits(SERVICE));
        order.min_out = 100 * UNIT;
        assert_ok!(execute(order));
        assert_eq!(
            Receipts::<Test>::get(BASE, 1).unwrap().outcome,
            Outcome::Refunded {
                error: Error::<Test>::SlippageExceeded.into()
            }
        );

        // Neither order left a trace: no tUSD, no swap, no credit.
        assert_eq!(outstanding(BASE), 0);
        assert_eq!(Pool::reserves(), pool);
        assert_eq!(Spent::iter().count(), 0);
        assert_eq!(outbox().len(), 2);
        assert_invariants();
    });
}

// ---------------------------------------------------------------- refunds

#[test]
fn a_failed_order_is_rolled_back_and_refunded() {
    new_test_ext().execute_with(|| {
        let pool = Pool::reserves();
        let mut order = order(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        order.min_out = 10 * UNIT;

        assert_ok!(execute(order));

        // Its nonce is used up, and nothing else happened on the hub.
        assert_eq!(NextOrder::<Test>::get(BASE), 1);
        assert_eq!(outstanding(BASE), 0);
        assert_eq!(Pool::reserves(), pool);
        assert_eq!(TaoSupply::<Test>::get(BASE), TaoBalance::from(0));
        assert_eq!(
            outbox(),
            vec![Outbound {
                bridge: BASE,
                nonce: 0,
                message: Message::Credit {
                    asset: SpokeAsset::Stable,
                    to: payer(),
                    amount: 4_000 * UNIT,
                    order: Some(0),
                    refund: true,
                    rate: 0,
                    order_limit: 0,
                    coin: 0,
                },
            }]
        );
        System::assert_has_event(
            Event::OrderRefunded {
                bridge: BASE,
                nonce: 0,
                payer: payer(),
                source: SpokeAsset::Stable,
                amount: 4_000 * UNIT,
                error: Error::<Test>::SlippageExceeded.into(),
            }
            .into(),
        );
        assert_invariants();
    });
}

#[test]
fn a_refused_sale_gives_the_tokens_back() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "Chutes");
        let shares = settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Alpha {
                netuid: netuid(CHUTES),
                to: wallet(),
            },
        );
        flush();
        let staked = MockStaking::staked(&Rails::alpha_vault(), netuid(CHUTES));

        // The seller wants more dollars than the tokens fetch.
        let mut order = order(
            SpokeAsset::Alpha(netuid(CHUTES)),
            shares,
            Destination::Stable {
                to: wallet(),
                coin: 0,
            },
        );
        order.min_out = 4_000 * UNIT;
        assert_ok!(execute(order));

        // The vault still holds the alpha and the spoke mints the shares again.
        assert_eq!(
            MockStaking::staked(&Rails::alpha_vault(), netuid(CHUTES)),
            staked
        );
        assert_eq!(AlphaSupply::<Test>::get(netuid(CHUTES), BASE), shares);
        assert_eq!(
            flush()[0].message,
            Message::Credit {
                asset: SpokeAsset::Alpha(netuid(CHUTES)),
                to: payer(),
                amount: shares,
                order: Some(1),
                refund: true,
                rate: 0,
                order_limit: 0,
                coin: 0,
            }
        );
        assert_invariants();
    });
}

#[test]
fn late_and_pointless_orders_are_refunded() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "Chutes");
        // The clock reads 1,000 seconds.
        let mut late = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        late.deadline = 999;
        assert_ok!(execute(late));
        assert_eq!(
            Receipts::<Test>::get(BASE, 0).unwrap().outcome,
            Outcome::Refunded {
                error: Error::<Test>::Expired.into()
            }
        );
        let mut on_time = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        on_time.deadline = 1_000;
        assert_ok!(execute(on_time));
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(UNIT));

        // An order that asks for what it paid with.
        assert_eq!(
            refunded(
                SpokeAsset::Stable,
                UNIT,
                Destination::Stable {
                    to: wallet(),
                    coin: 0
                }
            ),
            Error::<Test>::InvalidRoute.into()
        );
        // An order of nothing, and one too small to become an account's balance.
        assert_eq!(
            settle(SpokeAsset::Stable, 0, Destination::NativeTusd { to: ALICE }),
            Outcome::Refunded {
                error: Error::<Test>::AmountTooLow.into()
            }
        );
        assert_eq!(
            refunded(
                SpokeAsset::Stable,
                1_000,
                Destination::NativeTusd { to: BOB }
            ),
            pallet_tusd::Error::<Test>::BelowMinimumBalance.into()
        );
        assert_invariants();
    });
}

// ---------------------------------------------------------------- outbox and receipts

#[test]
fn a_relayer_gets_each_message_with_the_validators_signatures() {
    new_test_ext().execute_with(|| {
        for index in 1..3 {
            assert_ok!(Rails::add_bridge_authority(
                RuntimeOrigin::root(),
                validator(index)
            ));
        }
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 2));
        // The validator set is new for no portal: before, the hub had one validator.
        let queued = outbox().len();
        for index in 0..2 {
            for (nonce, _) in Outbox::<Test>::iter_prefix(BASE).collect::<Vec<_>>() {
                let _ = sign_message(index, BASE, nonce);
            }
        }
        let first = NextMessage::<Test>::get(BASE);
        settled(
            SpokeAsset::Stable,
            400 * UNIT,
            Destination::Tao { to: wallet() },
        );
        assert_eq!(outbox().len(), queued + 1);
        let record = Outbox::<Test>::get(BASE, first).unwrap();
        // Nothing to relay before the threshold signed.
        assert!(
            Rails::relayable(BASE)
                .iter()
                .all(|ready| ready.nonce != first)
        );
        // A validator signs only once, and only with its own key.
        assert_ok!(sign_message(2, BASE, first));
        assert!(sign_message(2, BASE, first).is_err());
        assert!(sign_message(3, BASE, first).is_err());
        assert_ok!(sign_message(0, BASE, first));
        let ready = Rails::relayable(BASE)
            .into_iter()
            .find(|ready| ready.nonce == first)
            .unwrap();
        assert_eq!(ready.id, record.id);
        assert_eq!(H256(sp_io::hashing::keccak_256(&ready.message)), record.id);
        // Hyperlane's metadata: the hook, the root, the index, and the signatures in the
        // order of the set.
        assert_eq!(&ready.metadata[..32], Rails::hook_id().as_bytes());
        assert_eq!(&ready.metadata[32..64], record.root.as_bytes());
        assert_eq!(&ready.metadata[64..68], &record.leaf.to_be_bytes());
        assert_eq!(ready.metadata.len(), 68 + 2 * 65);
        let digest = checkpoint_digest(
            HUB_DOMAIN,
            Rails::hook_id(),
            record.root,
            record.leaf,
            record.id,
        );
        let signer = |at: usize| {
            crate::transport::recover(ready.metadata[at..at + 65].try_into().unwrap(), &digest)
        };
        assert_eq!(signer(68), Some(validator(0)));
        assert_eq!(signer(68 + 65), Some(validator(2)));
        // Delivered once the threshold saw it on the spoke.
        let delivered = Attestation::Delivered {
            bridge: BASE,
            nonce: first,
        };
        assert_ok!(attest(1, delivered.clone()));
        assert!(Outbox::<Test>::get(BASE, first).is_some());
        assert_ok!(attest(2, delivered.clone()));
        assert!(Outbox::<Test>::get(BASE, first).is_none());
        System::assert_last_event(
            Event::MessageDelivered {
                bridge: BASE,
                nonce: first,
            }
            .into(),
        );
        // A message that was delivered cannot be delivered again: its id is spent on the
        // spoke, and the hub has nothing left of it to attest.
        assert_noop!(attest(0, delivered), Error::<Test>::InvalidAttestation);
    });
}

#[test]
fn a_new_validator_set_reaches_the_portals_signed_by_the_old_one() {
    new_test_ext().execute_with(|| {
        let before = NextMessage::<Test>::get(BASE);
        assert_ok!(Rails::add_bridge_authority(
            RuntimeOrigin::root(),
            validator(1)
        ));
        let record = Outbox::<Test>::get(BASE, before).unwrap();
        assert_eq!(
            record.message,
            Message::ValidatorSet {
                epoch: 2,
                validators: vec![validator(0), validator(1)].try_into().unwrap(),
                // One of one becomes two of two: the share that must agree stays.
                threshold: 2,
            }
        );
        // The set of the epoch before signs it: the new validator cannot.
        assert_eq!(record.epoch, 1);
        assert!(sign_message(1, BASE, before).is_err());
        assert_ok!(sign_message(0, BASE, before));
        // Messages queued from now are the new set's.
        settled(
            SpokeAsset::Stable,
            400 * UNIT,
            Destination::Tao { to: wallet() },
        );
        let after = NextMessage::<Test>::get(BASE) - 1;
        assert_eq!(Outbox::<Test>::get(BASE, after).unwrap().epoch, 2);
        assert_ok!(sign_message(1, BASE, after));
        // The threshold is one to the number of validators.
        assert_noop!(
            Rails::set_bridge_threshold(RuntimeOrigin::root(), 3),
            Error::<Test>::InvalidThreshold
        );
        assert_noop!(
            Rails::set_bridge_threshold(RuntimeOrigin::root(), 0),
            Error::<Test>::InvalidThreshold
        );
        assert_ok!(Rails::remove_bridge_authority(
            RuntimeOrigin::root(),
            validator(0)
        ));
        assert_eq!(
            crate::BridgeAuthorities::<Test>::get().into_inner(),
            vec![validator(1)]
        );
    });
}

#[test]
fn a_bridge_starts_disabled_and_the_admin_starts_it() {
    new_test_ext().execute_with(|| {
        const NEW: u32 = 10;
        assert_ok!(Tusd::set_bridge(
            RuntimeOrigin::root(),
            NEW,
            pallet_tusd::BridgeRoute {
                origin: OriginChain::Evm(10),
                domain: NEW,
                portal: portal(NEW),
                asset: subtensor_runtime_common::rails::StableAsset::Usdc,
            },
            TusdBalance::from(u64::MAX / 4),
            TusdBalance::from(u64::MAX / 4),
            1,
        ));
        assert_ok!(Rails::set_bridge_limits(
            RuntimeOrigin::root(),
            OriginChain::Evm(10),
            WIDE_LIMITS
        ));
        // Disabled: no order and no message but a validator set.
        let order = Order {
            nonce: 0,
            ..order(
                SpokeAsset::Stable,
                UNIT,
                Destination::NativeTusd { to: ALICE },
            )
        };
        assert!(execute_on(NEW, order.clone()).is_err());
        assert_ok!(Rails::add_bridge_authority(
            RuntimeOrigin::root(),
            validator(1)
        ));
        assert!(matches!(
            Outbox::<Test>::get(NEW, 0).unwrap().message,
            Message::ValidatorSet { .. }
        ));
        // The admin starts one bridge: the portal learns it, with its chain's limits.
        assert_ok!(Rails::start(
            RuntimeOrigin::root(),
            crate::StartTarget::Bridge(NEW)
        ));
        assert_eq!(Outbox::<Test>::get(NEW, 1).unwrap().message, Message::Start);
        assert!(matches!(
            Outbox::<Test>::get(NEW, 2).unwrap().message,
            Message::Limits { .. }
        ));
        assert_noop!(
            Rails::start(RuntimeOrigin::root(), crate::StartTarget::All),
            Error::<Test>::AlreadyStarted
        );
        assert_ok!(execute_on(NEW, order));
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(UNIT));
    });
}

#[test]
fn an_order_waits_while_its_bridges_queue_is_full() {
    new_test_ext().execute_with(|| {
        for _ in 0..MAX_OUTBOX {
            settled(
                SpokeAsset::Stable,
                40 * UNIT,
                Destination::Tao { to: wallet() },
            );
        }
        // Neither a settlement nor a refund can be answered: the order is not taken, and
        // the transport delivers it again once the gateway has made room.
        let settles = order(
            SpokeAsset::Stable,
            40 * UNIT,
            Destination::Tao { to: wallet() },
        );
        assert_not_settled!(execute(settles.clone()), Error::<Test>::OutboxFull);
        let mut refunds = settles.clone();
        refunds.min_out = u64::MAX;
        assert_not_settled!(execute(refunds), Error::<Test>::OutboxFull);
        // Every order has an answer if it fails, so the rule is the same for all.
        assert_not_settled!(
            execute(order(
                SpokeAsset::Stable,
                40 * UNIT,
                Destination::NativeTusd { to: ALICE },
            )),
            Error::<Test>::OutboxFull
        );
        // An order of another bridge goes through: its queue is its own.
        let mut on_ethereum = order(
            SpokeAsset::Stable,
            40 * UNIT,
            Destination::NativeTao { to: ALICE },
        );
        on_ethereum.nonce = NextOrder::<Test>::get(ETHEREUM);
        on_ethereum.min_out = u64::MAX;
        assert_ok!(execute_on(ETHEREUM, on_ethereum));
        assert_eq!(NextMessage::<Test>::get(ETHEREUM), 1);

        flush();
        let mut again = settles;
        again.nonce = NextOrder::<Test>::get(BASE);
        assert_ok!(execute(again));
        assert_invariants();
    });
}

#[test]
fn receipts_are_kept_for_recent_orders_only() {
    new_test_ext().execute_with(|| {
        for _ in 0..RECEIPTS_KEPT + 3 {
            settled(
                SpokeAsset::Stable,
                UNIT,
                Destination::NativeTusd { to: ALICE },
            );
        }
        let kept: Vec<u64> = {
            let mut nonces: Vec<u64> = Receipts::<Test>::iter_prefix(BASE)
                .map(|(nonce, _)| nonce)
                .collect();
            nonces.sort();
            nonces
        };
        assert_eq!(kept, (3..RECEIPTS_KEPT + 3).collect::<Vec<_>>());
        let receipt = Receipts::<Test>::get(BASE, RECEIPTS_KEPT + 2).unwrap();
        assert_eq!(receipt.block, System::block_number() as u32);
        assert_eq!(receipt.outcome, Outcome::Settled { amount_out: UNIT });
    });
}

#[test]
fn admin_passes_over_an_order_that_cannot_be_delivered() {
    new_test_ext().execute_with(|| {
        settled(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        // Order 1 cannot be decoded by the gateway, so order 2 waits behind it.
        let mut waiting = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        waiting.nonce = 2;
        assert_not_settled!(execute(waiting.clone()), Error::<Test>::OrderOutOfSequence);

        assert_noop!(
            Rails::skip_order(RuntimeOrigin::root(), BASE, 2),
            Error::<Test>::OrderOutOfSequence
        );
        assert_noop!(
            Rails::skip_order(RuntimeOrigin::root(), BASE, 0),
            Error::<Test>::OrderOutOfSequence
        );
        assert_ok!(Rails::skip_order(RuntimeOrigin::root(), BASE, 1));
        System::assert_last_event(
            Event::OrderSkipped {
                bridge: BASE,
                nonce: 1,
            }
            .into(),
        );
        assert_eq!(
            Receipts::<Test>::get(BASE, 1).unwrap().outcome,
            Outcome::Skipped
        );

        assert_ok!(execute(waiting));
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(2 * UNIT));
    });
}

// ---------------------------------------------------------------- paying from Bittensor

#[test]
fn an_account_exits_tusd_to_the_stablecoin() {
    new_test_ext().execute_with(|| {
        // An exit pays the bridge's reserve for its message, in TAO.
        fund_tao(ALICE, UNIT);
        // The dollars came in through Base.
        settled(
            SpokeAsset::Stable,
            500 * UNIT,
            Destination::NativeTusd { to: ALICE },
        );

        assert_ok!(Rails::bridge_out(
            RuntimeOrigin::signed(ALICE),
            BASE,
            NativeAsset::Tusd,
            200 * UNIT,
            Destination::Stable {
                to: wallet(),
                coin: 0
            },
            200 * UNIT
        ));

        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(300 * UNIT));
        assert_eq!(outstanding(BASE), 300 * UNIT);
        assert_eq!(
            flush()[0].message,
            Message::Credit {
                asset: SpokeAsset::Stable,
                to: wallet(),
                amount: 200 * UNIT,
                order: None,
                refund: false,
                rate: 0,
                order_limit: 0,
                coin: 0,
            }
        );
        System::assert_has_event(
            Event::BridgedOut {
                who: ALICE,
                bridge: BASE,
                source: NativeAsset::Tusd,
                amount: 200 * UNIT,
                destination: Destination::Stable {
                    to: wallet(),
                    coin: 0,
                },
                amount_out: 200 * UNIT,
            }
            .into(),
        );
        // A bridge releases only what it brought in.
        assert_noop!(
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                ETHEREUM,
                NativeAsset::Tusd,
                100 * UNIT,
                Destination::Stable {
                    to: wallet(),
                    coin: 0
                },
                0
            ),
            pallet_tusd::Error::<Test>::RedeemExceedsOutstanding
        );
        assert_invariants();
    });
}

#[test]
fn an_account_wraps_tao_and_buys_alpha_tokens() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "Chutes");
        fund_tao(ALICE, 101 * UNIT);

        assert_ok!(Rails::bridge_out(
            RuntimeOrigin::signed(ALICE),
            BASE,
            NativeAsset::Tao,
            40 * UNIT,
            Destination::Tao { to: wallet() },
            // The TAO vault's first stake keeps the existential deposit.
            40 * UNIT - EXISTENTIAL_DEPOSIT
        ));
        // The TAO vault staked it: its first stake keeps the existential deposit.
        assert_eq!(
            TaoSupply::<Test>::get(BASE),
            TaoBalance::from(40 * UNIT - EXISTENTIAL_DEPOSIT)
        );
        assert_eq!(Rails::tao_holdings(), (40 * UNIT - EXISTENTIAL_DEPOSIT, 0));

        assert_ok!(Rails::bridge_out(
            RuntimeOrigin::signed(ALICE),
            BASE,
            NativeAsset::Tao,
            10 * UNIT,
            Destination::Alpha {
                netuid: netuid(CHUTES),
                to: wallet()
            },
            0
        ));
        assert_eq!(
            AlphaSupply::<Test>::get(netuid(CHUTES), BASE),
            10 * UNIT * ALPHA_PER_TAO
        );
        // The exits paid nothing for their messages.
        assert_eq!(Balances::free_balance(ALICE), TaoBalance::from(51 * UNIT));
        assert_eq!(flush().len(), 2);
        assert_invariants();
    });
}

#[test]
fn a_payment_from_bittensor_fails_as_a_whole() {
    new_test_ext().execute_with(|| {
        fund_tao(ALICE, 101 * UNIT);
        let pay = |destination: Destination<AccountId>, min_out: u64| {
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                NativeAsset::Tao,
                10 * UNIT,
                destination,
                min_out,
            )
        };
        // Less than the minimum: nothing moved, nothing queued.
        assert_noop!(
            pay(
                Destination::Stable {
                    to: wallet(),
                    coin: 0
                },
                4_000 * UNIT
            ),
            Error::<Test>::SlippageExceeded
        );
        // What an account does directly on Bittensor is not a bridge payment.
        for destination in [
            Destination::NativeTao { to: BOB },
            Destination::NativeTusd { to: BOB },
            Destination::Credits {
                netuid: netuid(LIUM),
                service: SERVICE,
                beneficiary: wallet(),
            },
        ] {
            assert_noop!(pay(destination, 0), Error::<Test>::InvalidRoute);
        }
        // A bridge that is disabled, and an account without the funds.
        assert_noop!(
            Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                7,
                NativeAsset::Tao,
                UNIT,
                Destination::Tao { to: wallet() },
                0
            ),
            Error::<Test>::BridgeDisabled
        );
        assert!(
            Rails::bridge_out(
                RuntimeOrigin::signed(BOB),
                BASE,
                NativeAsset::Tao,
                UNIT,
                Destination::Tao { to: wallet() },
                0
            )
            .is_err()
        );
        assert_invariants();
    });
}

// ---------------------------------------------------------------- a subnet that ends

#[test]
fn a_dissolved_subnets_tokens_redeem_the_tao_its_stake_was_paid_out_in() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "Chutes");
        let alpha = Destination::Alpha {
            netuid: netuid(CHUTES),
            to: wallet(),
        };
        let shares = settled(SpokeAsset::Stable, 4_000 * UNIT, alpha.clone());
        flush();
        let vault = Rails::alpha_vault();

        // The subnet is being dissolved: its stake is not paid out yet.
        set_subnet_status(CHUTES, SubnetStatus::Dissolving);
        for (source, destination) in [
            (SpokeAsset::Stable, alpha.clone()),
            (
                SpokeAsset::Alpha(netuid(CHUTES)),
                Destination::NativeTao { to: ALICE },
            ),
        ] {
            assert_eq!(
                refunded(source, shares / 4, destination),
                Error::<Test>::MarketSettling.into()
            );
        }
        assert_eq!(Rails::alpha_rate(netuid(CHUTES)), None);

        // Dissolution pays the vault's stake to the vault account as 8 TAO.
        set_subnet_status(CHUTES, SubnetStatus::Absent);
        pay_out_dissolved(CHUTES, 8 * UNIT);
        flush();

        // The token can no longer be bought.
        assert_eq!(
            refunded(SpokeAsset::Stable, 4_000 * UNIT, alpha.clone()),
            Error::<Test>::MarketClosed.into()
        );
        // A quarter of the shares redeem a quarter of what the subnet paid the vault,
        // whoever comes first.
        let pot = 8 * UNIT;
        let first = settled(
            SpokeAsset::Alpha(netuid(CHUTES)),
            shares / 4,
            Destination::NativeTao { to: ALICE },
        );
        assert_eq!(first, pot / 4);
        let rest = settled(
            SpokeAsset::Alpha(netuid(CHUTES)),
            shares - shares / 4,
            Destination::NativeTao { to: BOB },
        );
        assert_eq!(rest, pot - pot / 4);
        // The pot is spent; the vault keeps its existential deposit for the other subnets.
        assert_eq!(
            crate::DissolvedPot::<Test>::get(netuid(CHUTES)),
            TaoBalance::from(0)
        );
        assert_eq!(
            Balances::free_balance(vault),
            TaoBalance::from(EXISTENTIAL_DEPOSIT)
        );
        assert_eq!(Markets::<Test>::get(netuid(CHUTES)).unwrap().shares, 0);

        // The netuid is registered again: another subnet, not this market's.
        set_subnet_status(CHUTES, SubnetStatus::Live { generation: 2 });
        assert_eq!(
            refunded(SpokeAsset::Stable, 4_000 * UNIT, alpha),
            Error::<Test>::MarketClosed.into()
        );
        assert_invariants();
    });
}

#[test]
fn a_netuid_registered_again_gets_a_market_of_its_own() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "Chutes");
        let old = Destination::Alpha {
            netuid: netuid(CHUTES),
            to: wallet(),
        };
        let shares = settled(SpokeAsset::Stable, 4_000 * UNIT, old.clone());
        flush();

        // The subnet ends with holders left, and another one registers at its netuid.
        set_subnet_status(CHUTES, SubnetStatus::Dissolving);
        set_subnet_status(CHUTES, SubnetStatus::Absent);
        pay_out_dissolved(CHUTES, 8 * UNIT);
        set_subnet_status(CHUTES, SubnetStatus::Live { generation: 2 });
        keep_vault_alive(CHUTES);
        // Before the new subnet's market opens, the admin blocks it and gives it a rate:
        // they wait for its market, and the old market keeps its own.
        assert_ok!(Rails::set_market_blocked(
            RuntimeOrigin::root(),
            netuid(CHUTES),
            true
        ));
        assert_ok!(Rails::set_bridge_netuid_limit(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            netuid(CHUTES),
            Some(TusdBalance::from(7 * UNIT))
        ));
        assert!(!crate::MarketBlocklist::<Test>::contains_key(netuid(
            CHUTES
        )));
        assert!(crate::NetuidLimits::<Test>::get(BASE_CHAIN, netuid(CHUTES)).is_none());

        // The new subnet's market has an id that no netuid takes, and its own token.
        let new = netuid(u16::MAX);
        assert_ok!(Rails::open_market(
            RuntimeOrigin::root(),
            netuid(CHUTES),
            (1_000_000 * UNIT).into()
        ));
        System::assert_has_event(
            crate::Event::MarketOpened {
                netuid: netuid(CHUTES),
                generation: 2,
                automatic: false,
                market: new,
            }
            .into(),
        );
        assert_eq!(Rails::market_of(netuid(CHUTES)), new);
        assert_eq!(Rails::market_subnet(new), netuid(CHUTES));
        // It opened with what the admin set early.
        assert!(crate::MarketBlocklist::<Test>::contains_key(new));
        assert_eq!(
            crate::NetuidLimits::<Test>::get(BASE_CHAIN, new),
            Some(TusdBalance::from(7 * UNIT))
        );
        assert!(crate::EarlyMarketBlocks::<Test>::get(netuid(CHUTES)).is_none());
        assert_ok!(Rails::set_market_blocked(
            RuntimeOrigin::root(),
            netuid(CHUTES),
            false
        ));
        assert_ok!(Rails::set_bridge_netuid_limit(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            netuid(CHUTES),
            None
        ));
        assert_eq!(crate::NextMarketId::<Test>::get(), u16::MAX - 1);
        assert_noop!(
            Rails::open_market(RuntimeOrigin::root(), netuid(CHUTES), UNIT.into()),
            Error::<Test>::MarketExists
        );
        // What the old subnet paid the vault stays with the old market.
        assert_eq!(
            crate::DissolvedPot::<Test>::get(netuid(CHUTES)),
            TaoBalance::from(8 * UNIT)
        );
        assert_ok!(Rails::list_market(
            RuntimeOrigin::root(),
            new,
            BASE,
            H160::repeat_byte(0xee)
        ));
        flush();

        // The new token is bought with stake on the new subnet; the old one still sells
        // for its share of the pot.
        let bought = settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Alpha {
                netuid: new,
                to: wallet(),
            },
        );
        assert!(bought > 0);
        assert_eq!(Markets::<Test>::get(new).unwrap().shares, bought);
        assert_eq!(Rails::market_status(new), Some(crate::MarketStatus::Open));
        assert_eq!(
            Rails::market_status(netuid(CHUTES)),
            Some(crate::MarketStatus::WindingDown)
        );
        assert_eq!(
            refunded(SpokeAsset::Stable, 4_000 * UNIT, old),
            Error::<Test>::MarketClosed.into()
        );
        assert!(Rails::alpha_rate(new).is_some());
        flush();
        // The admin names the subnet by its netuid: the block and the rate are for the
        // market of the subnet that lives there now.
        assert_ok!(Rails::set_market_blocked(
            RuntimeOrigin::root(),
            netuid(CHUTES),
            true
        ));
        assert!(crate::MarketBlocklist::<Test>::contains_key(new));
        assert!(!crate::MarketBlocklist::<Test>::contains_key(netuid(
            CHUTES
        )));
        assert_ok!(Rails::set_market_blocked(
            RuntimeOrigin::root(),
            netuid(CHUTES),
            false
        ));
        assert_ok!(Rails::set_bridge_netuid_limit(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            netuid(CHUTES),
            Some(TusdBalance::from(u64::MAX / 8))
        ));
        assert!(crate::NetuidLimits::<Test>::get(BASE_CHAIN, new).is_some());
        flush();

        // The new subnet ends too: each market redeems what its own subnet paid.
        set_subnet_status(CHUTES, SubnetStatus::Dissolving);
        set_subnet_status(CHUTES, SubnetStatus::Absent);
        pay_out_dissolved(CHUTES, 5 * UNIT);
        let redeemed = settled(
            SpokeAsset::Alpha(netuid(CHUTES)),
            shares,
            Destination::NativeTao { to: ALICE },
        );
        assert_eq!(redeemed, 8 * UNIT);
        assert_eq!(Markets::<Test>::get(netuid(CHUTES)).unwrap().shares, 0);
        let redeemed = settled(
            SpokeAsset::Alpha(new),
            bought,
            Destination::NativeTao { to: BOB },
        );
        assert_eq!(redeemed, 5 * UNIT);
        assert_invariants();
    });
}

// ---------------------------------------------------------------- quotes

#[test]
fn a_quote_is_what_the_order_then_delivers_and_changes_nothing() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "Chutes");
        add_subnet(LIUM, "lium.io");
        add_service(LIUM, SERVICE);
        let alpha = Destination::Alpha {
            netuid: netuid(CHUTES),
            to: wallet(),
        };
        for destination in [
            Destination::NativeTusd { to: ALICE },
            Destination::NativeTao { to: ALICE },
            Destination::Tao { to: wallet() },
            alpha.clone(),
            credits(SERVICE),
        ] {
            let root = sp_io::storage::root(sp_runtime::StateVersion::V1);
            let quote =
                Rails::quote_order(BASE, SpokeAsset::Stable, 400 * UNIT, destination.clone());
            assert_eq!(
                sp_io::storage::root(sp_runtime::StateVersion::V1),
                root,
                "a quote changed state"
            );
            assert_eq!(
                quote,
                Ok(settled(SpokeAsset::Stable, 400 * UNIT, destination))
            );
        }
        flush();
        // A sale, and orders that would be refunded or dropped.
        let shares = AlphaSupply::<Test>::get(netuid(CHUTES), BASE);
        let quote = Rails::quote_order(
            BASE,
            SpokeAsset::Alpha(netuid(CHUTES)),
            shares,
            Destination::Stable {
                to: wallet(),
                coin: 0,
            },
        );
        assert_eq!(
            quote,
            Ok(settled(
                SpokeAsset::Alpha(netuid(CHUTES)),
                shares,
                Destination::Stable {
                    to: wallet(),
                    coin: 0
                }
            ))
        );
        assert_eq!(
            Rails::quote_order(BASE, SpokeAsset::Stable, UNIT, credits(STRANGER)),
            Err(NO_SERVICE)
        );
        assert_eq!(
            Rails::quote_order(
                BASE,
                SpokeAsset::Tao,
                UNIT,
                Destination::Stable {
                    to: wallet(),
                    coin: 0
                }
            ),
            Err(Error::<Test>::Unbacked.into())
        );
        assert_eq!(
            Rails::quote_order(
                7,
                SpokeAsset::Stable,
                UNIT,
                Destination::NativeTusd { to: ALICE }
            ),
            Err(Error::<Test>::BridgeDisabled.into())
        );
    });
}

#[test]
fn a_payment_from_bittensor_is_quoted_as_it_then_settles() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "Chutes");
        fund_tao(ALICE, 101 * UNIT);
        // The bridge releases only the dollars it brought in.
        settled(
            SpokeAsset::Stable,
            10_000 * UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        for (source, amount, destination) in [
            (
                NativeAsset::Tusd,
                200 * UNIT,
                Destination::Stable {
                    to: wallet(),
                    coin: 0,
                },
            ),
            (
                NativeAsset::Tao,
                10 * UNIT,
                Destination::Stable {
                    to: wallet(),
                    coin: 0,
                },
            ),
            (
                NativeAsset::Tao,
                10 * UNIT,
                Destination::Tao { to: wallet() },
            ),
            (
                NativeAsset::Tusd,
                200 * UNIT,
                Destination::Alpha {
                    netuid: netuid(CHUTES),
                    to: wallet(),
                },
            ),
        ] {
            let root = sp_io::storage::root(sp_runtime::StateVersion::V1);
            let quote =
                Rails::quote_bridge_out(&ALICE, BASE, source, amount, destination.clone()).unwrap();
            assert_eq!(sp_io::storage::root(sp_runtime::StateVersion::V1), root);
            // With the quote as the minimum the payment goes through; with one more it fails.
            assert_noop!(
                Rails::bridge_out(
                    RuntimeOrigin::signed(ALICE),
                    BASE,
                    source,
                    amount,
                    destination.clone(),
                    quote + 1
                ),
                Error::<Test>::SlippageExceeded
            );
            assert_ok!(Rails::bridge_out(
                RuntimeOrigin::signed(ALICE),
                BASE,
                source,
                amount,
                destination,
                quote
            ));
        }
        // What would fail is quoted as its error. Bob can pay the reserve of the message,
        // and has no tUSD.
        fund_tao(BOB, UNIT);
        assert_eq!(
            Rails::quote_bridge_out(
                &BOB,
                BASE,
                NativeAsset::Tusd,
                UNIT,
                Destination::Stable {
                    to: wallet(),
                    coin: 0
                }
            ),
            Err(pallet_tusd::Error::<Test>::InsufficientBalance.into())
        );
        assert_ok!(Rails::set_paused(RuntimeOrigin::signed(GUARDIAN), true));
        assert_eq!(
            Rails::quote_bridge_out(
                &ALICE,
                BASE,
                NativeAsset::Tao,
                UNIT,
                Destination::Tao { to: wallet() }
            ),
            Err(Error::<Test>::Paused.into())
        );
        assert_eq!(
            Rails::quote_order(
                BASE,
                SpokeAsset::Stable,
                UNIT,
                Destination::NativeTusd { to: ALICE }
            ),
            Err(Error::<Test>::Paused.into())
        );
    });
}

// ---------------------------------------------------------------- vault arithmetic

#[test]
fn vault_arithmetic_rounds_against_the_trader() {
    // An empty vault: one share for one alpha.
    assert_eq!(shares_for_alpha(5 * UNIT, 0, 0), Some(5 * UNIT));
    assert_eq!(
        alpha_for_shares(5 * UNIT, 5 * UNIT, 5 * UNIT),
        Some(5 * UNIT)
    );
    assert_eq!(rate(0, 0), RATE_SCALE);
    assert_eq!(rate(5 * UNIT, 5 * UNIT), RATE_SCALE);
    assert_eq!(rate(3 * UNIT + 2 * VIRTUAL as u64, UNIT), 3 * RATE_SCALE);

    for (staked, shares) in [
        (0, 0),
        (1, 1),
        (7 * UNIT + 3, 5 * UNIT + 1),
        (21_000_000 * UNIT, 13_000_000 * UNIT),
        (u64::MAX, u64::MAX / 3),
        (u64::MAX / 7, u64::MAX),
    ] {
        for amount in [1, 999, UNIT, 123_456_789_012, u64::MAX / 2] {
            // Buying and selling back at once never returns more than was paid.
            if let Some(minted) = shares_for_alpha(amount, staked, shares)
                && let (Some(staked_after), Some(shares_after)) =
                    (staked.checked_add(amount), shares.checked_add(minted))
            {
                let back = alpha_for_shares(minted, staked_after, shares_after).unwrap();
                assert!(back <= amount, "{staked} {shares} {amount}: {back}");
                // And the rate does not fall for those who stay.
                assert!(rate(staked_after, shares_after) >= rate(staked, shares));
            }
            // Redeeming never takes more than a share's worth, so the rate cannot fall.
            if amount <= shares {
                let paid = alpha_for_shares(amount, staked, shares).unwrap();
                assert!(paid <= staked || shares == 0);
                assert!(rate(staked.saturating_sub(paid), shares - amount) >= rate(staked, shares));
            }
        }
    }
}

#[test]
fn a_gift_to_the_vault_cannot_round_the_next_buyer_away() {
    // The classic attack on a share vault: buy the smallest share, give the vault a
    // fortune, and let the next buyer's shares round down to nothing.
    let attacker_alpha = 1u64;
    let attacker_shares = shares_for_alpha(attacker_alpha, 0, 0).unwrap();
    assert_eq!(attacker_shares, 1);
    let gift = 1_000_000 * UNIT;
    let staked = attacker_alpha + gift;

    // The victim buys with a thousand alpha.
    let victim_alpha = 1_000 * UNIT;
    let victim_shares = shares_for_alpha(victim_alpha, staked, attacker_shares).unwrap();
    assert!(victim_shares > 0, "the victim got nothing");
    let staked = staked + victim_alpha;
    let shares = attacker_shares + victim_shares;

    // The victim's shares are worth what she paid, to a millionth.
    let victim_back = alpha_for_shares(victim_shares, staked, shares).unwrap();
    assert!(victim_back >= victim_alpha - victim_alpha / 1_000_000);
    // The attacker's share recovers next to nothing of the gift: it went to the virtual share.
    let attacker_back = alpha_for_shares(attacker_shares, staked, shares).unwrap();
    assert!(attacker_back < gift / 100_000, "{attacker_back}");
}

// ---------------------------------------------------------------- everything at once

/// Random orders of every kind, payments from Bittensor, emissions and gateway flushes.
/// Whatever is settled, refunded or rejected: the hub account ends empty, the reserve
/// covers canonical TAO, every vault covers its shares, and no nonce is reused.
#[test]
fn hub_invariants_hold_under_random_operations() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "Chutes");
        open_market(LIUM, "lium.io");
        add_service(LIUM, SERVICE);
        fund_tao(ALICE, 1_000 * UNIT);
        fund_tusd(ALICE, 400_000 * UNIT);
        let mut state = 0xD1B5_4A32_D192_ED03u64;
        let mut next = move |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound.max(1)
        };
        let mut outcomes = [0u32; 3];
        let first_message = NextMessage::<Test>::get(BASE);
        let mut message_nonces = Vec::new();
        for step in 0..2_500u64 {
            System::set_block_number(100 + step / 2);
            let market = if next(2) == 0 { CHUTES } else { LIUM };
            let to = H160::repeat_byte(next(4) as u8);
            let destination = match next(7) {
                0 => Destination::Stable { to, coin: 0 },
                1 => Destination::Tao { to },
                2 => Destination::Alpha {
                    netuid: netuid(market),
                    to,
                },
                3 => Destination::Credits {
                    netuid: netuid(LIUM),
                    service: SERVICE,
                    beneficiary: to,
                },
                4 => Destination::NativeTusd { to: BOB },
                5 => Destination::NativeTao { to: BOB },
                _ => Destination::Alpha {
                    netuid: netuid(LIUM),
                    to,
                },
            };
            match next(10) {
                // An order from Base.
                0..=5 => {
                    // Now and then the portal claims a burn beyond its supply.
                    let beyond = if next(6) == 0 { 1 + next(UNIT) } else { 0 };
                    let pick = next(u64::MAX);
                    let burn = |supply: u64| match beyond {
                        0 => pick % (supply + 1),
                        _ => supply + beyond,
                    };
                    let (source, amount) = match next(3) {
                        0 => (SpokeAsset::Stable, next(3_000 * UNIT)),
                        1 => (SpokeAsset::Tao, burn(TaoSupply::<Test>::get(BASE).into())),
                        _ => (
                            SpokeAsset::Alpha(netuid(market)),
                            burn(AlphaSupply::<Test>::get(netuid(market), BASE)),
                        ),
                    };
                    let mut order = order(source, amount, destination);
                    order.min_out = next(3) * next(40 * UNIT);
                    let nonce = order.nonce;
                    match execute(order) {
                        Ok(()) => match Receipts::<Test>::get(BASE, nonce).unwrap().outcome {
                            Outcome::Settled { .. } => outcomes[0] += 1,
                            Outcome::Refunded { .. } => outcomes[1] += 1,
                            _ => outcomes[2] += 1,
                        },
                        Err(error) => assert_eq!(error, Error::<Test>::OutboxFull.into()),
                    }
                }
                // A payment from Bittensor.
                6 | 7 => {
                    let source = if next(2) == 0 {
                        NativeAsset::Tao
                    } else {
                        NativeAsset::Tusd
                    };
                    let _ = Rails::bridge_out(
                        RuntimeOrigin::signed(ALICE),
                        BASE,
                        source,
                        next(20 * UNIT),
                        destination,
                        0,
                    );
                }
                // Emissions.
                8 => accrue(market, next(5 * UNIT)),
                // The gateway hands messages to the transport.
                _ => message_nonces.extend(flush().into_iter().map(|outbound| outbound.nonce)),
            }
            assert_invariants();
        }
        message_nonces.extend(flush().into_iter().map(|outbound| outbound.nonce));
        assert!(outcomes.iter().all(|count| *count > 50), "{outcomes:?}");
        // Every message nonce of the bridge went out exactly once, in order.
        assert_eq!(
            message_nonces,
            (first_message..NextMessage::<Test>::get(BASE)).collect::<Vec<_>>()
        );
    });
}

/// A quote knows no payer: the allowlist does not bind it, and it stays on afterwards.
#[test]
fn a_quote_is_given_while_the_beta_allowlist_is_on() {
    new_test_ext().execute_with(|| {
        assert_ok!(Rails::set_beta_allowlist(RuntimeOrigin::root(), true));
        assert!(
            Rails::quote_order(
                BASE,
                SpokeAsset::Stable,
                1_000 * UNIT,
                Destination::Tao { to: wallet() }
            )
            .is_ok()
        );
        assert!(crate::BetaAllowlistEnabled::<Test>::get());
    });
}

#[test]
fn while_the_beta_allowlist_is_on_only_its_payers_are_served_and_the_others_refunded() {
    new_test_ext().execute_with(|| {
        // Off by default: everyone is served.
        assert!(!crate::BetaAllowlistEnabled::<Test>::get());
        settled(
            SpokeAsset::Stable,
            1_000 * UNIT,
            Destination::Tao { to: wallet() },
        );

        assert_ok!(Rails::set_beta_allowlist(RuntimeOrigin::root(), true));
        assert_eq!(
            refunded(
                SpokeAsset::Stable,
                1_000 * UNIT,
                Destination::Tao { to: wallet() }
            ),
            Error::<Test>::NotAllowlisted.into()
        );

        let payers: frame_support::BoundedVec<
            H160,
            frame_support::traits::ConstU32<{ crate::MAX_BETA_PAYERS }>,
        > = vec![payer(), H160::repeat_byte(7)].try_into().unwrap();
        assert_ok!(Rails::set_beta_payers(RuntimeOrigin::root(), payers, true));
        assert!(crate::BetaAllowlist::<Test>::contains_key(payer()));
        settled(
            SpokeAsset::Stable,
            1_000 * UNIT,
            Destination::Tao { to: wallet() },
        );

        // Taken off the list: refunded again.
        assert_ok!(Rails::set_beta_payers(
            RuntimeOrigin::root(),
            vec![payer()].try_into().unwrap(),
            false
        ));
        assert!(!crate::BetaAllowlist::<Test>::contains_key(payer()));
        assert!(crate::BetaAllowlist::<Test>::contains_key(
            H160::repeat_byte(7)
        ));
        assert_eq!(
            refunded(
                SpokeAsset::Stable,
                1_000 * UNIT,
                Destination::Tao { to: wallet() }
            ),
            Error::<Test>::NotAllowlisted.into()
        );

        // The list turned off: everyone is served again.
        assert_ok!(Rails::set_beta_allowlist(RuntimeOrigin::root(), false));
        settled(
            SpokeAsset::Stable,
            1_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        assert_invariants();
    });
}

#[test]
fn only_the_admin_sets_the_beta_allowlist() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            Rails::set_beta_allowlist(RuntimeOrigin::signed(ALICE), true),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Rails::set_beta_payers(
                RuntimeOrigin::signed(ALICE),
                vec![payer()].try_into().unwrap(),
                true
            ),
            DispatchError::BadOrigin
        );
    });
}

// ---------------------------------------------------------------- totals and interest

/// Walks the markets on idle until the walk has passed every netuid once, and returns the
/// totals that it sent to Base.
fn totals_sent() -> Vec<crate::TotalsEntry> {
    flush();
    let steps = NETUID_BOUND / crate::totals::TOTALS_NETUIDS_PER_BLOCK + 2;
    for _ in 0..steps {
        Rails::report_totals_on_idle(frame_support::weights::Weight::MAX);
    }
    let messages = flush();
    let totals: Vec<_> = messages
        .iter()
        .filter(|outbound| outbound.bridge == BASE)
        .filter_map(|outbound| match &outbound.message {
            Message::Totals { entries } => Some(entries.to_vec()),
            _ => None,
        })
        .collect();
    assert!(
        totals.len() <= 1,
        "one message carries the totals of a walk"
    );
    totals.into_iter().flatten().collect()
}

#[test]
fn the_hub_sends_the_totals_of_many_tokens_in_one_message_when_they_are_due() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "Chutes");
        open_market(LIUM, "Lium");
        for raw in [CHUTES, LIUM] {
            settled(
                SpokeAsset::Stable,
                4_000 * UNIT,
                Destination::Alpha {
                    netuid: netuid(raw),
                    to: wallet(),
                },
            );
        }
        let assets = |entries: Vec<crate::TotalsEntry>| -> Vec<SpokeAsset> {
            entries.iter().map(|entry| entry.asset).collect()
        };
        // Both tokens' first totals, in one message.
        let first = totals_sent();
        assert_eq!(
            assets(first.clone()),
            vec![
                SpokeAsset::Alpha(netuid(LIUM)),
                SpokeAsset::Alpha(netuid(CHUTES))
            ]
        );
        // Both tokens were bought for as much.
        assert_eq!(first[0].stake, first[1].stake);
        let staked = u64::try_from(first[0].stake).unwrap();
        // Nothing changed: nothing is sent.
        assert!(totals_sent().is_empty());
        // Half a percent waits for the period.
        accrue(CHUTES, staked / 200);
        assert!(totals_sent().is_empty());
        let period = crate::TotalsPolicyOf::<Test>::get().period;
        System::set_block_number(System::block_number() + u64::from(period));
        assert_eq!(
            assets(totals_sent()),
            vec![SpokeAsset::Alpha(netuid(CHUTES))]
        );
        // Two percent go at once.
        accrue(LIUM, staked / 50);
        let sent = totals_sent();
        assert_eq!(assets(sent.clone()), vec![SpokeAsset::Alpha(netuid(LIUM))]);
        assert_eq!(sent[0].stake, u128::from(staked + staked / 50));
        // The admin sets the policy.
        assert_noop!(
            Rails::set_totals_policy(RuntimeOrigin::signed(ALICE), crate::TotalsPolicy::default()),
            DispatchError::BadOrigin
        );
        assert_ok!(Rails::set_totals_policy(
            RuntimeOrigin::root(),
            crate::TotalsPolicy {
                period: 0,
                change: sp_runtime::Permill::one(),
            }
        ));
        accrue(CHUTES, 1_000);
        assert_eq!(
            assets(totals_sent()),
            vec![SpokeAsset::Alpha(netuid(CHUTES))]
        );
    });
}

/// A spoke whose queue is full misses the totals of a walk. They are not recorded as sent
/// to it: once its queue has room they reach it after the policy's period, although the
/// rate of the token has not changed since.
#[test]
fn totals_that_a_full_queue_missed_are_sent_again_after_the_period() {
    new_test_ext().execute_with(|| {
        open_market(CHUTES, "Chutes");
        settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Alpha {
                netuid: netuid(CHUTES),
                to: wallet(),
            },
        );
        flush();
        // Two passes: the first one finishes the walk that is under way.
        let walk = || {
            let steps = 2 * (NETUID_BOUND / crate::totals::TOTALS_NETUIDS_PER_BLOCK + 1);
            for _ in 0..steps {
                Rails::report_totals_on_idle(frame_support::weights::Weight::MAX);
            }
        };
        let chutes_totals = |messages: Vec<Outbound>| {
            messages.iter().any(|outbound| {
                outbound.bridge == BASE
                    && matches!(&outbound.message, Message::Totals { entries }
                        if entries.iter().any(|entry| entry.asset == SpokeAsset::Alpha(netuid(CHUTES))))
            })
        };
        // The queue of Base is full: the walk finds the totals due and Base misses them.
        while Rails::has_room(BASE) {
            assert_ok!(Rails::enqueue(BASE, Message::OrderLimit { limit: 0 }));
        }
        walk();
        assert!(!chutes_totals(outbox()));
        flush();

        // Base has room again. Nothing changed, and within the period nothing is sent.
        walk();
        assert!(!chutes_totals(flush()));
        let period = crate::TotalsPolicyOf::<Test>::get().period;
        System::set_block_number(System::block_number() + u64::from(period));
        walk();
        assert!(chutes_totals(flush()));
        // Now Base has them: an unchanged rate is not sent again.
        System::set_block_number(System::block_number() + u64::from(period));
        walk();
        assert!(!chutes_totals(flush()));
        assert_invariants();
    });
}

/// What a harvest brings enters the rate of sTAO over a basket period, and the walk of
/// the totals tells the spokes the rate that the lock released, with no other harvest.
#[test]
fn the_rate_of_stao_grows_after_a_harvest_and_reaches_the_spokes() {
    new_test_ext().execute_with(|| {
        settled(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Tao { to: wallet() },
        );
        flush();
        let before = Rails::tao_rate();
        let vault = Rails::tao_vault();
        let hotkey = Rails::tao_hotkey();
        RootEarned::insert((vault, hotkey), MIN_HARVEST);
        System::set_block_number(System::block_number() + crate::MIN_TAO_HARVEST_GAP as u64);
        assert_ok!(Rails::harvest_tao(RuntimeOrigin::signed(ALICE)));
        // Locked at first: the rate has not moved.
        assert_eq!(Rails::tao_rate(), before);
        flush();

        let period = <Test as crate::Config>::BasketPeriod::get()
            .max(crate::TotalsPolicyOf::<Test>::get().period);
        System::set_block_number(System::block_number() + u64::from(period));
        let after = Rails::tao_rate();
        assert!(after > before, "{after} > {before}");
        let sent = totals_sent();
        let tao = sent
            .iter()
            .find(|entry| entry.asset == SpokeAsset::Tao)
            .expect("the walk reports sTAO");
        assert_eq!(tao.stake, u128::from(Rails::tao_index()));
        assert_eq!(tao.shares, u128::from(crate::TaoShares::<Test>::get()));
        // Reported once: nothing changed since.
        assert!(
            totals_sent()
                .iter()
                .all(|entry| entry.asset != SpokeAsset::Tao)
        );
    });
}

#[test]
fn the_portals_interest_becomes_protocol_liquidity_in_the_pool() {
    new_test_ext().execute_with(|| {
        assert_ok!(Rails::set_beta_allowlist(RuntimeOrigin::root(), true));
        // Only the portal of the bridge sends it.
        assert_eq!(
            refunded(SpokeAsset::Stable, 50 * UNIT, Destination::Interest),
            Error::<Test>::InvalidRoute.into()
        );
        flush();
        // The portal is its payer, and the beta allowlist does not apply to it.
        let mut interest = order(SpokeAsset::Stable, 50 * UNIT, Destination::Interest);
        interest.payer = H160::from_slice(&portal(BASE).0[12..]);
        let nonce = interest.nonce;
        let before = Pool::reserves().tusd;
        assert_ok!(execute(interest));
        assert_eq!(
            Receipts::<Test>::get(BASE, nonce).unwrap().outcome,
            Outcome::Settled {
                amount_out: 50 * UNIT
            }
        );
        assert_eq!(Pool::reserves().tusd, before + 50 * UNIT);
        let protocol = pallet_liquidity_book::Pallet::<Test>::protocol_account();
        assert_eq!(
            pallet_liquidity_book::Positions::<Test>::iter_prefix(protocol).count(),
            pallet_liquidity_book::PROTOCOL_BINS as usize
        );
        // The tUSD is backed by the stablecoin in the portal; nothing goes back.
        assert_eq!(outstanding(BASE), 50 * UNIT);
        assert!(outbox().is_empty());
        assert_hub_empty();
        assert_invariants();
    });
}

#[test]
fn slots_set_before_the_start_go_out_with_it() {
    new_test_ext().execute_with(|| {
        const NEW: u32 = 10;
        assert_ok!(Tusd::set_bridge(
            RuntimeOrigin::root(),
            NEW,
            pallet_tusd::BridgeRoute {
                origin: OriginChain::Evm(10),
                domain: NEW,
                portal: portal(NEW),
                asset: subtensor_runtime_common::rails::StableAsset::Usdc,
            },
            TusdBalance::from(u64::MAX / 4),
            TusdBalance::from(u64::MAX / 4),
            1,
        ));
        assert_ok!(Rails::add_bridge_authority(
            RuntimeOrigin::root(),
            validator(1)
        ));
        // The admin sets the slots first: the bridge is not served, and starts all the same.
        assert_ok!(Rails::set_max_order_slots(RuntimeOrigin::root(), NEW, 2));
        assert!(!crate::ChainPortals::<Test>::get(OriginChain::Evm(10)).contains(&NEW));
        assert_ok!(Rails::start(
            RuntimeOrigin::root(),
            crate::StartTarget::Bridge(NEW)
        ));
        assert!(crate::ChainPortals::<Test>::get(OriginChain::Evm(10)).contains(&NEW));
        assert_eq!(Outbox::<Test>::get(NEW, 1).unwrap().message, Message::Start);
        assert_eq!(
            Outbox::<Test>::get(NEW, 3).unwrap().message,
            Message::OrderLimit { limit: 2 }
        );
        assert_noop!(
            Rails::start(RuntimeOrigin::root(), crate::StartTarget::Bridge(NEW)),
            Error::<Test>::AlreadyStarted
        );
    });
}

#[test]
fn a_full_queue_still_takes_a_change_of_the_validator_set() {
    new_test_ext().execute_with(|| {
        for _ in 0..MAX_OUTBOX {
            settled(
                SpokeAsset::Stable,
                40 * UNIT,
                Destination::Tao { to: wallet() },
            );
        }
        assert_noop!(
            Rails::send_bridge_limits(RuntimeOrigin::root(), BASE, None),
            Error::<Test>::OutboxFull
        );
        // A stolen key leaves the set although the queue is full.
        let before = Pending::<Test>::get(BASE);
        assert_ok!(Rails::add_bridge_authority(
            RuntimeOrigin::root(),
            validator(7)
        ));
        assert_eq!(Pending::<Test>::get(BASE), before + 1);
        assert!(matches!(
            outbox().last().unwrap().message,
            Message::ValidatorSet { .. }
        ));
        // It takes a place of its own: none that an order slot was promised.
        assert_eq!(Rails::queue_used(BASE), u64::from(before));
        assert_eq!(crate::PendingSetChanges::<Test>::get(BASE), 1);
        Rails::do_try_state().unwrap();
    });
}

#[test]
fn a_replaced_validator_keeps_the_threshold_and_leaves_no_votes() {
    new_test_ext().execute_with(|| {
        for index in 1..3u8 {
            assert_ok!(Rails::add_bridge_authority(
                RuntimeOrigin::root(),
                validator(index)
            ));
        }
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 2));
        // Validator 2 attests an order, then the admin replaces it.
        let order = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        let nonce = NextOrder::<Test>::get(BASE);
        let order = Order { nonce, ..order };
        let body: crate::OrderBody = wire::encode_order(&order).try_into().unwrap();
        assert_ok!(attest(
            2,
            Attestation::Order {
                bridge: BASE,
                nonce,
                body,
            }
        ));
        assert_eq!(crate::OrderVoters::<Test>::get(BASE, nonce).len(), 1);
        assert_noop!(
            Rails::replace_bridge_authority(RuntimeOrigin::root(), validator(2), validator(1)),
            Error::<Test>::AuthorityExists
        );
        assert_noop!(
            Rails::replace_bridge_authority(RuntimeOrigin::root(), validator(5), validator(6)),
            Error::<Test>::AuthorityUnknown
        );
        assert_ok!(Rails::replace_bridge_authority(
            RuntimeOrigin::root(),
            validator(2),
            validator(3)
        ));
        assert_eq!(crate::BridgeThreshold::<Test>::get(), 2);
        assert_eq!(
            crate::BridgeAuthorities::<Test>::get().into_inner(),
            vec![validator(0), validator(1), validator(3)]
        );
        // The vote of the validator that left is gone.
        assert!(crate::OrderVoters::<Test>::get(BASE, nonce).is_empty());
        assert_eq!(
            crate::OrderVotes::<Test>::iter_prefix((BASE, nonce)).count(),
            0
        );
        assert_ok!(execute_on(BASE, order));
        assert_invariants();
    });
}

#[test]
fn retired_epochs_have_their_messages_signed_by_the_heir() {
    new_test_ext().execute_with(|| {
        // A message of epoch 1 waits; the set changes to epoch 2.
        settled(
            SpokeAsset::Stable,
            400 * UNIT,
            Destination::Tao { to: wallet() },
        );
        let old = NextMessage::<Test>::get(BASE) - 1;
        assert_ok!(sign_message(0, BASE, old));
        assert_ok!(Rails::replace_bridge_authority(
            RuntimeOrigin::root(),
            validator(0),
            validator(1)
        ));
        let change = NextMessage::<Test>::get(BASE) - 1;
        assert_eq!(Outbox::<Test>::get(BASE, old).unwrap().epoch, 1);
        // The heir is a set that the hub has, from `below` to the one in force.
        assert_noop!(
            Rails::retire_epochs(RuntimeOrigin::root(), BASE, 2, 3),
            Error::<Test>::InvalidThreshold
        );
        assert_noop!(
            Rails::retire_epochs(RuntimeOrigin::signed(ALICE), BASE, 2, 2),
            sp_runtime::DispatchError::BadOrigin
        );
        // The change to the heir's set is signed by the old set and not delivered yet:
        // the portal does not know the heir.
        assert_noop!(
            Rails::retire_epochs(RuntimeOrigin::root(), BASE, 2, 2),
            Error::<Test>::SetChangePending
        );
        assert_ok!(sign_message(0, BASE, change));
        assert_ok!(attest(
            1,
            Attestation::Delivered {
                bridge: BASE,
                nonce: change
            }
        ));
        assert_ok!(Rails::retire_epochs(RuntimeOrigin::root(), BASE, 2, 2));
        // The old message waits for the heir's signatures: the old key signs it no more.
        // It keeps its epoch, as the portal does.
        let record = Outbox::<Test>::get(BASE, old).unwrap();
        assert_eq!(record.epoch, 1);
        assert_eq!(Rails::signing_epoch(BASE, 1), 2);
        assert!(crate::Signatures::<Test>::get(BASE, old).is_empty());
        assert!(sign_message(0, BASE, old).is_err());
        // A retirement goes above the last one.
        assert_noop!(
            Rails::retire_epochs(RuntimeOrigin::root(), BASE, 2, 2),
            Error::<Test>::AlreadyRetired
        );
        // A later set retires the heir too: the old message goes to the newest heir, as
        // the portal's `RailsIsm` sends it, and not to the heir before.
        assert_ok!(Rails::add_bridge_authority(
            RuntimeOrigin::root(),
            validator(2)
        ));
        let second = NextMessage::<Test>::get(BASE) - 1;
        assert_ok!(sign_message(1, BASE, second));
        // Two of two attest the delivery now.
        for index in [1, 2] {
            assert_ok!(attest(
                index,
                Attestation::Delivered {
                    bridge: BASE,
                    nonce: second
                }
            ));
        }
        assert_ok!(Rails::retire_epochs(RuntimeOrigin::root(), BASE, 3, 3));
        assert_eq!(Rails::signing_epoch(BASE, 1), 3);
        assert_eq!(Rails::signing_epoch(BASE, 2), 3);
        assert_eq!(Rails::signing_epoch(BASE, 3), 3);
        assert!(sign_message(0, BASE, old).is_err());
        assert_ok!(sign_message(1, BASE, old));
        assert_ok!(sign_message(2, BASE, old));
        assert_invariants();
    });
}

#[test]
fn a_validator_that_left_keeps_its_post_quantum_key_while_its_messages_wait() {
    new_test_ext().execute_with(|| {
        use crate::AttestationPolicy as Policy;
        for index in [0u8, 1] {
            assert_ok!(Rails::set_pq_key(
                RuntimeOrigin::root(),
                validator(index),
                Some(Box::new(pq_key(index)))
            ));
        }
        // A message of epoch 1 waits; validator 0 leaves the set.
        settled(
            SpokeAsset::Stable,
            400 * UNIT,
            Destination::Tao { to: wallet() },
        );
        assert_ok!(Rails::replace_bridge_authority(
            RuntimeOrigin::root(),
            validator(0),
            validator(1)
        ));
        assert_ok!(Rails::set_attestation_policy(
            RuntimeOrigin::root(),
            Policy::Hybrid
        ));
        assert_noop!(
            Rails::set_pq_key(RuntimeOrigin::root(), validator(0), None),
            Error::<Test>::PqKeyMissing
        );
    });
}

#[test]
fn post_quantum_signing_waits_for_the_messages_of_validators_that_left() {
    new_test_ext().execute_with(|| {
        use crate::AttestationPolicy as Policy;
        // A message of epoch 1 waits; validator 0 leaves the set.
        settled(
            SpokeAsset::Stable,
            400 * UNIT,
            Destination::Tao { to: wallet() },
        );
        let old = NextMessage::<Test>::get(BASE) - 1;
        assert_ok!(Rails::set_pq_key(
            RuntimeOrigin::root(),
            validator(1),
            Some(Box::new(pq_key(1)))
        ));
        assert_ok!(Rails::replace_bridge_authority(
            RuntimeOrigin::root(),
            validator(0),
            validator(1)
        ));
        // Validator 0 has no key and still has to sign message `old`.
        assert_noop!(
            Rails::set_attestation_policy(RuntimeOrigin::root(), Policy::Hybrid),
            Error::<Test>::PqKeyMissing
        );
        // The heir signs the old messages once the portals have the change: the policy
        // can change.
        for bridge in [BASE, ETHEREUM] {
            let change = NextMessage::<Test>::get(bridge) - 1;
            assert_ok!(sign_message(0, bridge, change));
            assert_ok!(attest(
                1,
                Attestation::Delivered {
                    bridge,
                    nonce: change
                }
            ));
            assert_ok!(Rails::retire_epochs(RuntimeOrigin::root(), bridge, 2, 2));
        }
        assert_eq!(
            Rails::signing_epoch(BASE, Outbox::<Test>::get(BASE, old).unwrap().epoch),
            2
        );
        assert_ok!(Rails::set_attestation_policy(
            RuntimeOrigin::root(),
            Policy::Hybrid
        ));
    });
}

#[test]
fn the_zero_address_is_no_bridge_validator() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            Rails::add_bridge_authority(RuntimeOrigin::root(), H160::zero()),
            Error::<Test>::InvalidAuthority
        );
        assert_noop!(
            Rails::replace_bridge_authority(RuntimeOrigin::root(), validator(0), H160::zero()),
            Error::<Test>::InvalidAuthority
        );
    });
}

/// The attestation of `order` from the portal of Base.
fn order_attestation(order: &Order<AccountId>) -> Attestation {
    Attestation::Order {
        bridge: BASE,
        nonce: order.nonce,
        body: wire::encode_order(order).try_into().unwrap(),
    }
}

/// Votes of validators that the admin replaced do not settle an order after the
/// replacement, even when they had made the order ready before it: the order waits for
/// the votes of the set in force.
#[test]
fn replaced_validators_votes_do_not_settle_a_ready_order_that_waits() {
    new_test_ext().execute_with(|| {
        // Validators 0, 1 and 2; two must agree.
        for index in 1..3 {
            assert_ok!(Rails::add_bridge_authority(
                RuntimeOrigin::root(),
                validator(index)
            ));
        }
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 2));

        // Validators 1 and 2 (their keys are compromised, or they followed a fork of the
        // spoke) attest a body for nonce 1 that the portal never emitted. Order 0 has not
        // arrived yet, so order 1 becomes ready and waits.
        let honest = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        let mut forged = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: BOB },
        );
        forged.nonce = 1;
        let forged_attestation = Attestation::Order {
            bridge: BASE,
            nonce: 1,
            body: wire::encode_order(&forged).try_into().unwrap(),
        };
        assert_ok!(attest(1, forged_attestation.clone()));
        assert_ok!(attest(2, forged_attestation));
        assert!(crate::ReadyOrders::<Test>::get(BASE, 1).is_some());

        // The admin replaces both keys. The set in force (0, 3, 4) has no vote for the
        // forged body.
        assert_ok!(Rails::replace_bridge_authority(
            RuntimeOrigin::root(),
            validator(1),
            validator(3)
        ));
        assert_ok!(Rails::replace_bridge_authority(
            RuntimeOrigin::root(),
            validator(2),
            validator(4)
        ));
        // The forged order is no longer ready: none of its voters is in the set.
        assert!(crate::ReadyOrders::<Test>::get(BASE, 1).is_none());

        // The honest order 0 settles on the votes of the new set.
        let honest_attestation = Attestation::Order {
            bridge: BASE,
            nonce: 0,
            body: wire::encode_order(&honest).try_into().unwrap(),
        };
        assert_ok!(attest(0, honest_attestation.clone()));
        assert_ok!(attest(3, honest_attestation));
        assert_eq!(NextOrder::<Test>::get(BASE), 1);
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(UNIT));

        // The hub does not settle order 1 on the votes of the replaced validators.
        Rails::on_idle(System::block_number(), Weight::MAX);
        assert_eq!(NextOrder::<Test>::get(BASE), 1);
        assert_eq!(Tusd::balance(&BOB), TusdBalance::from(0));
    });
}

// PROTECTED_REGRESSION: an order made ready only by validators who later left the set must not settle; changes require explicit human approval.
#[test]
fn a_set_change_drops_an_order_that_only_departed_validators_made_ready() {
    new_test_ext().execute_with(|| {
        for index in 1..3 {
            assert_ok!(Rails::add_bridge_authority(
                RuntimeOrigin::root(),
                validator(index)
            ));
        }
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 2));
        let honest = Order {
            nonce: 0,
            ..order(
                SpokeAsset::Stable,
                UNIT,
                Destination::NativeTusd { to: ALICE },
            )
        };
        let forged = Order {
            nonce: 1,
            ..order(
                SpokeAsset::Stable,
                UNIT,
                Destination::NativeTusd { to: BOB },
            )
        };

        // Validators 1 and 2, a threshold, make a forged order 1 ready while order 0 waits.
        assert_ok!(attest(1, order_attestation(&forged)));
        assert_ok!(attest(2, order_attestation(&forged)));
        assert!(crate::ReadyOrders::<Test>::get(BASE, 1).is_some());
        assert_eq!(NextOrder::<Test>::get(BASE), 0);

        // The admin replaces both keys. The set keeps its size and threshold of two.
        assert_ok!(Rails::replace_bridge_authority(
            RuntimeOrigin::root(),
            validator(1),
            validator(3)
        ));
        assert_ok!(Rails::replace_bridge_authority(
            RuntimeOrigin::root(),
            validator(2),
            validator(4)
        ));

        // The honest order 0 settles with the new set.
        assert_ok!(attest(0, order_attestation(&honest)));
        assert_ok!(attest(3, order_attestation(&honest)));
        assert_eq!(NextOrder::<Test>::get(BASE), 1);
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(UNIT));

        // No validator of the set in force attested order 1: it must not settle.
        Rails::on_idle(System::block_number(), Weight::MAX);
        assert_eq!(NextOrder::<Test>::get(BASE), 1);
        assert_eq!(Tusd::balance(&BOB), TusdBalance::from(0));
        assert!(crate::ReadyOrders::<Test>::get(BASE, 1).is_none());
        // The departed validators' votes are gone, so the set in force can attest the
        // real order 1 later.
        assert!(crate::OrderVoters::<Test>::get(BASE, 1).is_empty());
        assert_invariants();
    });
}

/// What a removed quorum made ready does not outlive its removal: the hub settles the
/// order that the set in force attests, not the one the removed validators attested.
#[test]
fn a_ready_order_of_removed_validators_does_not_settle() {
    new_test_ext().execute_with(|| {
        for index in 1..4 {
            assert_ok!(Rails::add_bridge_authority(
                RuntimeOrigin::root(),
                validator(index)
            ));
        }
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 2));
        let honest0 = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        assert_eq!(honest0.nonce, 0);
        let honest1 = Order {
            nonce: 1,
            ..honest0.clone()
        };
        let forged1 = Order {
            nonce: 1,
            destination: Destination::NativeTusd { to: BOB },
            ..honest0.clone()
        };
        let body = |o: &Order<AccountId>| -> crate::OrderBody {
            wire::encode_order(o).try_into().unwrap()
        };
        // Validators 2 and 3, whose keys leaked, attest a forged order 1 ahead of the
        // portal. Order 0 is not settled yet, so order 1 only becomes ready.
        assert_ok!(attest(2, order_attestation(&forged1)));
        assert_ok!(attest(3, order_attestation(&forged1)));
        let forged_hash = H256(sp_io::hashing::keccak_256(&body(&forged1)));
        assert_eq!(crate::ReadyOrders::<Test>::get(BASE, 1), Some(forged_hash));
        assert_eq!(NextOrder::<Test>::get(BASE), 0);

        // Root removes both. The threshold stays two, of validators 0 and 1.
        assert_ok!(Rails::remove_bridge_authority(
            RuntimeOrigin::root(),
            validator(2)
        ));
        assert_ok!(Rails::remove_bridge_authority(
            RuntimeOrigin::root(),
            validator(3)
        ));
        assert_eq!(crate::BridgeThreshold::<Test>::get(), 2);

        // Nothing that only removed validators attested is ready.
        assert_ne!(crate::ReadyOrders::<Test>::get(BASE, 1), Some(forged_hash));

        // The set in force settles orders 0 and 1 as the portal sent them.
        assert_ok!(attest(0, order_attestation(&honest0)));
        assert_ok!(attest(1, order_attestation(&honest0)));
        assert_ok!(attest(0, order_attestation(&honest1)));
        assert_ok!(attest(1, order_attestation(&honest1)));
        Rails::on_idle(1, Weight::MAX);
        assert_eq!(NextOrder::<Test>::get(BASE), 2);
        assert_eq!(Tusd::balance(&BOB), TusdBalance::from(0));
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(2 * UNIT));
        assert_invariants();
    });
}

/// A ready order keeps its place across a set change when enough of its voters stay,
/// and loses it when the admin raises the threshold above the votes it has left; the
/// set in force then makes it ready again.
#[test]
fn a_ready_order_stays_ready_while_the_set_in_force_backs_it() {
    new_test_ext().execute_with(|| {
        for index in 1..4 {
            assert_ok!(Rails::add_bridge_authority(
                RuntimeOrigin::root(),
                validator(index)
            ));
        }
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 2));
        let first = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        let second = Order {
            nonce: 1,
            ..first.clone()
        };
        // Validators 1, 2 and 3 make order 1 ready ahead of order 0.
        for index in 1..4 {
            assert_ok!(attest(index, order_attestation(&second)));
        }
        let ready = crate::ReadyOrders::<Test>::get(BASE, 1);
        assert!(ready.is_some());

        // One voter leaves: two of the set in force still back it.
        assert_ok!(Rails::remove_bridge_authority(
            RuntimeOrigin::root(),
            validator(3)
        ));
        assert_eq!(crate::ReadyOrders::<Test>::get(BASE, 1), ready);
        assert_eq!(crate::OrderVoters::<Test>::get(BASE, 1).len(), 2);

        // A threshold of three is more than its two votes: it waits again.
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 3));
        assert!(crate::ReadyOrders::<Test>::get(BASE, 1).is_none());
        // The validator that left comes back (the threshold grows to four, and root sets
        // it to three again); its earlier vote is gone, so it votes again.
        assert_ok!(Rails::add_bridge_authority(
            RuntimeOrigin::root(),
            validator(3)
        ));
        assert_eq!(crate::BridgeThreshold::<Test>::get(), 4);
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 3));
        assert!(crate::ReadyOrders::<Test>::get(BASE, 1).is_none());
        assert_ok!(attest(3, order_attestation(&second)));
        assert_eq!(crate::ReadyOrders::<Test>::get(BASE, 1), ready);

        // Lowering the threshold keeps it ready, and both settle in sequence.
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 2));
        assert_eq!(crate::ReadyOrders::<Test>::get(BASE, 1), ready);
        assert_ok!(attest(0, order_attestation(&first)));
        assert_ok!(attest(1, order_attestation(&first)));
        assert_eq!(NextOrder::<Test>::get(BASE), 1);
        Rails::on_idle(1, Weight::MAX);
        assert_eq!(NextOrder::<Test>::get(BASE), 2);
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(2 * UNIT));
        assert_invariants();
    });
}

/// When the set change takes the ready body's votes away, another body that the set in
/// force backs becomes ready in its place. This holds for the order at the head too,
/// which waits while the hub is paused.
#[test]
fn a_set_change_makes_the_body_that_the_set_in_force_backs_ready() {
    new_test_ext().execute_with(|| {
        for index in 1..4 {
            assert_ok!(Rails::add_bridge_authority(
                RuntimeOrigin::root(),
                validator(index)
            ));
        }
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 2));
        assert_ok!(Rails::set_paused(RuntimeOrigin::root(), true));
        let honest = order(
            SpokeAsset::Stable,
            UNIT,
            Destination::NativeTusd { to: ALICE },
        );
        let forged = Order {
            destination: Destination::NativeTusd { to: BOB },
            ..honest.clone()
        };
        // Validators 2 and 3 make a forged head ready while the hub is paused; validator
        // 0 attests the honest body.
        assert_ok!(attest(2, order_attestation(&forged)));
        assert_ok!(attest(3, order_attestation(&forged)));
        assert_ok!(attest(0, order_attestation(&honest)));
        let forged_hash = crate::ReadyOrders::<Test>::get(BASE, 0).unwrap();

        // Root removes validator 2: the forged body keeps one vote of the set in force,
        // less than the threshold of two, and the head is no longer ready.
        assert_ok!(Rails::remove_bridge_authority(
            RuntimeOrigin::root(),
            validator(2)
        ));
        assert_eq!(crate::ReadyOrders::<Test>::get(BASE, 0), None);
        // Removing validator 3 too leaves the honest vote only; a threshold of one then
        // makes the honest body ready.
        assert_ok!(Rails::remove_bridge_authority(
            RuntimeOrigin::root(),
            validator(3)
        ));
        assert_ok!(Rails::set_bridge_threshold(RuntimeOrigin::root(), 1));
        let ready = crate::ReadyOrders::<Test>::get(BASE, 0).unwrap();
        assert_ne!(ready, forged_hash);
        assert_eq!(crate::OrderVotes::<Test>::iter_prefix((BASE, 0)).count(), 1);

        assert_ok!(Rails::set_paused(RuntimeOrigin::root(), false));
        Rails::on_idle(1, Weight::MAX);
        assert_eq!(NextOrder::<Test>::get(BASE), 1);
        assert_eq!(Tusd::balance(&ALICE), TusdBalance::from(UNIT));
        assert_eq!(Tusd::balance(&BOB), TusdBalance::from(0));
        assert_invariants();
    });
}
