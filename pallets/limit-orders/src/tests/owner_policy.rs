#![allow(clippy::expect_used, clippy::unwrap_used)]

use frame_support::assert_ok;
use sp_core::{Pair, ed25519};
use sp_keyring::Sr25519Keyring as AccountKeyring;

use super::mock::*;
use crate::{OrderSignature, OrderType, VersionedOrder, pallet::Pallet as LimitOrders};

use codec::Encode;

fn signed_order() -> crate::SignedOrder<AccountId> {
    let mut signed = wrapped_order();
    signed.signature = OrderSignature::Sr25519(AccountKeyring::Alice.sign(&signed.order.encode()));
    signed
}

fn wrapped_order() -> crate::SignedOrder<AccountId> {
    make_signed_order(
        AccountKeyring::Alice,
        bob(),
        netuid(),
        OrderType::LimitBuy,
        1_000,
        u64::MAX,
        u64::MAX,
        sp_runtime::Perbill::zero(),
        fee_recipient(),
        None,
    )
}

// PROTECTED_REGRESSION: every classical owner signature obeys the runtime authorization policy; changes require explicit human approval.
#[test]
fn classical_owner_policy_applies_to_every_signature_form() {
    new_test_ext().execute_with(|| {
        let raw = signed_order();
        let wrapped = wrapped_order();
        let order_id = order_id(&wrapped.order);
        assert!(LimitOrders::<Test>::verify_order(&raw));
        assert!(LimitOrders::<Test>::verify_wrapped(&wrapped, order_id));

        let pair = ed25519::Pair::from_seed(&[7; 32]);
        let mut readable = wrapped_order();
        let VersionedOrder::V1(order) = &mut readable.order else {
            panic!("V1 order");
        };
        order.signer = pair.public().into();
        let message = LimitOrders::<Test>::render_order(&readable.order);
        let payload = [b"<Bytes>".as_slice(), &message, b"</Bytes>"].concat();
        readable.signature =
            OrderSignature::Ed25519(pair.sign(&sp_core::hashing::blake2_256(&payload)));
        assert!(LimitOrders::<Test>::verify_readable(&readable));

        ProtectedOrderSigner::set(Some(alice()));
        assert!(!LimitOrders::<Test>::verify_order(&raw));
        assert!(!LimitOrders::<Test>::verify_wrapped(&wrapped, order_id));
        ProtectedOrderSigner::set(Some(readable.order.signer().clone()));
        assert!(!LimitOrders::<Test>::verify_readable(&readable));
    });
}

#[test]
fn approved_orders_do_not_require_a_classical_owner_signature() {
    new_test_ext().execute_with(|| {
        let signed = signed_order();
        let terms = signed.order.with_nonce(0).unwrap();
        assert_ok!(LimitOrders::<Test>::authorize_order(
            RuntimeOrigin::signed(alice()),
            terms.clone()
        ));
        let signed = crate::SignedOrder {
            order: terms,
            signature: OrderSignature::AccountApproved,
            partial_fill: None,
        };
        ProtectedOrderSigner::set(Some(alice()));
        let approved = LimitOrders::<Test>::authenticated_order(&signed)
            .unwrap()
            .expect("existing account approval remains valid");
        assert_eq!(approved.order.view().signer, alice());
        assert!(matches!(approved.order, VersionedOrder::V1(_)));
    });
}
