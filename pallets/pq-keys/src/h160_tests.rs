#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]

use super::mock::*;
use crate::*;
use bip32::secp256k1::elliptic_curve::sec1::ToEncodedPoint;
use frame_support::{assert_noop, assert_ok, pallet_prelude::ValidateUnsigned};
use pallet_evm::AddressMapping;
use sp_core::{H160, Pair, U256, ecdsa};
use sp_runtime::transaction_validity::{InvalidTransaction, TransactionSource};

fn pair() -> ecdsa::Pair {
    ecdsa::Pair::from_seed(&[1; 32])
}

fn address(pair: &ecdsa::Pair) -> H160 {
    let public = bip32::secp256k1::PublicKey::from_sec1_bytes(&pair.public().0).unwrap();
    let uncompressed = public.to_encoded_point(false);
    H160::from_slice(&sp_io::hashing::keccak_256(&uncompressed.as_bytes()[1..])[12..])
}

fn signatures(
    pair: &ecdsa::Pair,
    public: &[u8; 1952],
    seed: &[u8; 32],
    genesis: [u8; 32],
) -> ([u8; 65], [u8; 3309]) {
    let address = address(pair);
    let message = h160_bind_message(&genesis, &address, public);
    let mut prefixed = b"\x19Ethereum Signed Message:\n".to_vec();
    prefixed.extend_from_slice(message.len().to_string().as_bytes());
    prefixed.extend_from_slice(&message);
    let eth = pair
        .sign_prehashed(&sp_io::hashing::keccak_256(&prefixed))
        .0;
    let pq = sign_ml_dsa_65(
        seed,
        &h160_bind_pq_payload(&genesis, &address),
        PQ_TRANSACTION_CONTEXT,
        &[2; 32],
    )
    .unwrap();
    (eth, pq)
}

fn call(pair: &ecdsa::Pair, public: Vec<u8>, eth: [u8; 65], pq: [u8; 3309]) -> Call<Test> {
    Call::bind_h160_with_ec_signature {
        address: address(pair),
        scheme: PqScheme::MlDsa65,
        pq_public: public.try_into().unwrap(),
        eth_signature: eth,
        pq_signature: pq.to_vec().try_into().unwrap(),
    }
}

#[test]
fn real_eip191_and_pq_signatures_bind_both_accounts() {
    new_test_ext().execute_with(|| {
        let pair = pair();
        let h160 = address(&pair);
        let public = ml_dsa_65_public_from_seed(&[3; 32]);
        let genesis: [u8; 32] = System::block_hash(0).into();
        let (eth, pq) = signatures(&pair, &public, &[3; 32], genesis);
        let bind = call(&pair, public.to_vec(), eth, pq);
        assert_ok!(PqKeys::validate_unsigned(
            TransactionSource::External,
            &bind
        ));
        assert_ok!(PqKeys::pre_dispatch(&bind));
        assert_ok!(PqKeys::bind_h160_with_ec_signature(
            RuntimeOrigin::none(),
            h160,
            PqScheme::MlDsa65,
            public.to_vec().try_into().unwrap(),
            eth,
            pq.to_vec().try_into().unwrap()
        ));
        let mapped = <Test as Config>::EvmAddressMapping::into_account_id(h160);
        assert_eq!(
            PqKeyOfH160::<Test>::get(h160).unwrap().public.as_slice(),
            public
        );
        assert_eq!(
            PqKeyOf::<Test>::get(mapped).unwrap().public.as_slice(),
            public
        );
        assert!(!PqKeys::ethereum_tx_allowed(&h160));
        assert_eq!(
            PqKeys::validate_unsigned(TransactionSource::External, &bind),
            Err(InvalidTransaction::BadProof.into())
        );
        assert_noop!(PqKeys::pre_dispatch(&bind), InvalidTransaction::BadProof);
    });
}

#[test]
fn h160_binding_rejects_wrong_keys_genesis_high_s_duplicates_freeze_and_cap() {
    new_test_ext().execute_with(|| {
        let pair = pair();
        let public = ml_dsa_65_public_from_seed(&[3; 32]);
        let genesis: [u8; 32] = System::block_hash(0).into();
        let (eth, pq) = signatures(&pair, &public, &[3; 32], genesis);
        let dispatch = |eth: [u8; 65], pq: [u8; 3309]| {
            PqKeys::bind_h160_with_ec_signature(
                RuntimeOrigin::none(),
                address(&pair),
                PqScheme::MlDsa65,
                public.to_vec().try_into().unwrap(),
                eth,
                pq.to_vec().try_into().unwrap(),
            )
        };
        let mut wrong_signer = eth;
        wrong_signer[0] ^= 1;
        assert_noop!(
            dispatch(wrong_signer, pq),
            Error::<Test>::InvalidEthereumSignature
        );
        let (_, wrong_genesis) = signatures(&pair, &public, &[3; 32], [9; 32]);
        assert_noop!(
            dispatch(eth, wrong_genesis),
            Error::<Test>::InvalidPqSignature
        );
        let mut high_s = eth;
        // n - s is high-s whenever the original signature was low-s.
        let mut s = U256::from_big_endian(&eth[32..64]);
        s = U256::from_dec_str(
            "115792089237316195423570985008687907852837564279074904382605163141518161494337",
        )
        .unwrap()
            - s;
        let s_bytes = s.to_big_endian();
        high_s[32..64].copy_from_slice(&s_bytes);
        assert_noop!(
            dispatch(high_s, pq),
            Error::<Test>::InvalidEthereumSignature
        );
        let wrong_pq = sign_ml_dsa_65(
            &[4; 32],
            &h160_bind_pq_payload(&genesis, &address(&pair)),
            PQ_TRANSACTION_CONTEXT,
            &[2; 32],
        )
        .unwrap();
        assert_noop!(dispatch(eth, wrong_pq), Error::<Test>::InvalidPqSignature);
        assert_ok!(dispatch(eth, pq));
        assert_noop!(dispatch(eth, pq), Error::<Test>::AlreadyBound);
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        assert_noop!(
            PqKeys::bind_h160_with_ec_signature(
                RuntimeOrigin::none(),
                H160::repeat_byte(9),
                PqScheme::MlDsa65,
                public.to_vec().try_into().unwrap(),
                eth,
                pq.to_vec().try_into().unwrap()
            ),
            Error::<Test>::EcFrozen
        );
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), false));
        MigrationsThisBlock::<Test>::put(4);
        assert_noop!(
            PqKeys::bind_h160_with_ec_signature(
                RuntimeOrigin::none(),
                H160::repeat_byte(9),
                PqScheme::MlDsa65,
                public.to_vec().try_into().unwrap(),
                eth,
                pq.to_vec().try_into().unwrap()
            ),
            Error::<Test>::MigrationLimitReached
        );
    });
}

#[test]
fn pq_payload_and_eip191_message_are_fixed_vectors() {
    let genesis = [1; 32];
    let address = H160::repeat_byte(2);
    let public = [3; 1952];
    let payload = h160_bind_pq_payload(&genesis, &address);
    assert_eq!(payload.len(), 32 + 20 + 22);
    assert_eq!(&payload[..32], &genesis);
    assert_eq!(&payload[32..52], address.as_bytes());
    assert_eq!(&payload[52..], b"bittensor/pq-bind-h160");
    let message = h160_bind_message(&genesis, &address, &public);
    assert!(message.starts_with(b"bittensor/pq-bind-h160\ngenesis: 0x01010101"));
    assert!(
        message
            .windows(52)
            .any(|v| v == b"\naddress: 0x0202020202020202020202020202020202020202".as_slice())
    );
    assert!(!message.ends_with(b"\n"));
}

#[test]
fn evm_call_requires_mapped_bound_origin_and_transfers_value_even_frozen() {
    new_test_ext().execute_with(|| {
        let source = H160::repeat_byte(4);
        let target = H160::repeat_byte(5);
        let mapped = <Test as Config>::EvmAddressMapping::into_account_id(source);
        let destination = <Test as Config>::EvmAddressMapping::into_account_id(target);
        let public = ml_dsa_65_public_from_seed(&[3; 32])
            .to_vec()
            .try_into()
            .unwrap();
        assert_ok!(Balances::force_set_balance(
            RuntimeOrigin::root(),
            mapped.clone(),
            1_000_000_000_000
        ));
        assert_noop!(
            PqKeys::evm_call(
                RuntimeOrigin::signed(account(1)),
                source,
                target,
                vec![],
                U256::zero(),
                21_000,
                1_000_000_000_u64.into(),
                None,
                vec![]
            ),
            sp_runtime::DispatchError::BadOrigin
        );
        assert_noop!(
            PqKeys::evm_call(
                RuntimeOrigin::signed(mapped.clone()),
                source,
                target,
                vec![],
                U256::zero(),
                21_000,
                1_000_000_000_u64.into(),
                None,
                vec![]
            ),
            Error::<Test>::UnboundH160
        );
        assert_ok!(PqKeys::do_bind_h160(source, PqScheme::MlDsa65, public));
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        let result = PqKeys::evm_call(
            RuntimeOrigin::signed(mapped.clone()),
            source,
            target,
            vec![],
            U256::from(1_000_000_000_u64),
            21_000,
            1_000_000_000_u64.into(),
            None,
            vec![],
        );
        assert_ok!(result);
        assert_eq!(Balances::free_balance(destination), 1);
        assert_eq!(System::account_nonce(&mapped), 1);
    });
}
