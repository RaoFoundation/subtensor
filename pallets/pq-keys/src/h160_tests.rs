#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]

use super::mock::*;
use crate::*;
use bip32::secp256k1::elliptic_curve::sec1::ToEncodedPoint;
use frame_support::{BoundedVec, assert_noop, assert_ok, pallet_prelude::ValidateUnsigned};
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
            Err(InvalidTransaction::Stale.into())
        );
        assert_noop!(PqKeys::pre_dispatch(&bind), InvalidTransaction::Stale);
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

#[test]
fn evm_create_and_create2_deploy_contracts_from_bound_h160_even_frozen() {
    new_test_ext().execute_with(|| {
        let source = H160::repeat_byte(0x41);
        let mapped = <Test as Config>::EvmAddressMapping::into_account_id(source);
        let public = ml_dsa_65_public_from_seed(&[41; 32])
            .to_vec()
            .try_into()
            .unwrap();
        assert_ok!(Balances::force_set_balance(
            RuntimeOrigin::root(),
            mapped.clone(),
            1_000_000_000_000
        ));
        pallet_evm::DisableWhitelistCheck::<Test>::put(true);
        let init = vec![0x60, 0x01, 0x60, 0x00, 0x53, 0x60, 0x01, 0x60, 0x00, 0xf3];

        assert_noop!(
            PqKeys::evm_create(
                RuntimeOrigin::signed(mapped.clone()),
                source,
                init.clone(),
                U256::zero(),
                100_000,
                1_000_000_000_u64.into(),
                None,
                vec![],
            ),
            Error::<Test>::UnboundH160
        );

        assert_ok!(PqKeys::do_bind_h160(source, PqScheme::MlDsa65, public));
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));

        assert_ok!(PqKeys::evm_create(
            RuntimeOrigin::signed(mapped.clone()),
            source,
            init.clone(),
            U256::zero(),
            100_000,
            1_000_000_000_u64.into(),
            None,
            vec![],
        ));
        assert_ok!(PqKeys::evm_create2(
            RuntimeOrigin::signed(mapped),
            source,
            init,
            sp_core::H256::repeat_byte(0x55),
            U256::zero(),
            100_000,
            1_000_000_000_u64.into(),
            None,
            vec![],
        ));
    });
}

#[test]
fn h160_binding_rejects_contracts_clears_eip7702_delegation_and_enforces_eip191_commitment() {
    new_test_ext().execute_with(|| {
        // #36: Non-7702 contract bytecode is rejected.
        let contract = H160::repeat_byte(0x51);
        pallet_evm::AccountCodes::<Test>::insert(contract, vec![0x60, 0x00, 0x60, 0x00, 0xf3]);
        let commitment = key_commitment(KeyAlg::P384Rolling, &[7; 49]);
        assert_noop!(
            PqKeys::do_bind_h160_commitment(contract, commitment),
            Error::<Test>::IncompatibleEvmMapping
        );

        // #36: 23-byte 0xef0100 EIP-7702 delegation is cleared on bind so evm_call succeeds.
        let delegated = H160::repeat_byte(0x52);
        let mut delegation = vec![0xef, 0x01, 0x00];
        delegation.extend_from_slice(&[0xaa; 20]);
        pallet_evm::AccountCodes::<Test>::insert(delegated, delegation);
        assert_ok!(PqKeys::do_bind_h160_commitment(delegated, commitment));
        assert!(pallet_evm::AccountCodes::<Test>::get(delegated).is_empty());

        // #37: Direct native binding on mapped account disables classical ethereum_tx_allowed.
        let half_bound = H160::repeat_byte(0x53);
        let half_mapped = <Test as Config>::EvmAddressMapping::into_account_id(half_bound);
        assert!(PqKeys::ethereum_tx_allowed(&half_bound));
        PqCommitmentOf::<Test>::insert(&half_mapped, commitment);
        assert!(!PqKeys::ethereum_tx_allowed(&half_bound));

        // #99: H160 commitment binding uses EIP-191 personal_sign message format.
        let pair = ecdsa::Pair::from_seed(&[54; 32]);
        let h160 = address(&pair);
        let genesis: [u8; 32] = System::block_hash(0).into();
        let msg = PqKeys::commitment_bind_message(&genesis, &h160, commitment);
        let expected = format!(
            "bittensor/pq-bind-h160-commitment\ngenesis: 0x{}\naddress: 0x{}\nalg: p384-rolling\ncommitment: 0x{}",
            hex::encode(genesis),
            hex::encode(h160.as_bytes()),
            hex::encode(commitment.hash.as_bytes()),
        );
        assert_eq!(msg, expected.as_bytes());
        // Raw keccak without EIP-191 prefix is rejected.
        let raw_sig = pair.sign_prehashed(&sp_io::hashing::keccak_256(&msg)).0;
        assert_noop!(
            PqKeys::bind_h160_with_commitment(RuntimeOrigin::none(), h160, commitment, raw_sig),
            Error::<Test>::InvalidEthereumSignature
        );
        // Proper EIP-191 personal_sign signature succeeds and provides unified tags (#93).
        let eip191_sig = pair.sign_prehashed(&ethereum_message_hash(&msg)).0;
        let bind_call = Call::bind_h160_with_commitment {
            address: h160,
            commitment,
            eth_signature: eip191_sig,
        };
        let validity = PqKeys::validate_unsigned(TransactionSource::External, &bind_call)
            .expect("valid EIP-191 commitment bind");
        let mapped = <Test as Config>::EvmAddressMapping::into_account_id(h160);
        let expected_h160_tag = codec::Encode::encode(&("PqKeyMigration", (b"pq-h160", h160).encode()));
        let expected_mapped_tag =
            codec::Encode::encode(&("PqKeyMigration", (b"address", &mapped).encode()));
        assert!(validity.provides.contains(&expected_h160_tag));
        assert!(validity.provides.contains(&expected_mapped_tag));
        assert_ok!(PqKeys::bind_h160_with_commitment(
            RuntimeOrigin::none(),
            h160,
            commitment,
            eip191_sig,
        ));
    });
}

// A pre-existing one-sided H160 or mapped-account PQ binding must be recoverable
// by completing the missing mirror when the submitted key/commitment matches,
// while rejecting conflicting keys and replayed complete bindings (#37).
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn one_sided_h160_bindings_can_be_completed_and_recover_evm_call_access() {
    // 1. Pre-existing H160-only direct key -> complete native mirror via EC bind.
    new_test_ext().execute_with(|| {
        let pair = pair();
        let h160 = address(&pair);
        let mapped = <Test as Config>::EvmAddressMapping::into_account_id(h160);
        let public = ml_dsa_65_public_from_seed(&[3; 32]);
        let other_public = ml_dsa_65_public_from_seed(&[4; 32]);
        let genesis: [u8; 32] = System::block_hash(0).into();
        let (eth, pq) = signatures(&pair, &public, &[3; 32], genesis);
        let (other_eth, other_pq) = signatures(&pair, &other_public, &[4; 32], genesis);

        let target = H160::from_low_u64_be(9);
        let target_mapped = <Test as Config>::EvmAddressMapping::into_account_id(target);
        assert_ok!(Balances::force_set_balance(
            RuntimeOrigin::root(),
            mapped.clone(),
            1_000_000_000_000
        ));
        PqKeyOfH160::<Test>::insert(
            h160,
            BoundPqKey {
                scheme: PqScheme::MlDsa65,
                public: public.to_vec().try_into().unwrap(),
            },
        );
        assert!(!PqKeys::ethereum_tx_allowed(&h160));
        // EVM calls fail before completion.
        assert_noop!(
            PqKeys::evm_call(
                RuntimeOrigin::signed(mapped.clone()),
                h160,
                target,
                vec![],
                U256::from(1_000_000_000_u64),
                21_000,
                1_000_000_000_u64.into(),
                None,
                vec![],
            ),
            Error::<Test>::UnboundH160
        );
        // Conflicting public key must be rejected in validate_unsigned and dispatch.
        let conflicting = call(&pair, other_public.to_vec(), other_eth, other_pq);
        assert_eq!(
            PqKeys::validate_unsigned(TransactionSource::External, &conflicting),
            Err(InvalidTransaction::Stale.into())
        );
        assert_noop!(
            PqKeys::bind_h160_with_ec_signature(
                RuntimeOrigin::none(),
                h160,
                PqScheme::MlDsa65,
                other_public.to_vec().try_into().unwrap(),
                other_eth,
                other_pq.to_vec().try_into().unwrap(),
            ),
            Error::<Test>::AlreadyBound
        );
        // Matching public key completes the missing native mirror.
        let matching = call(&pair, public.to_vec(), eth, pq);
        assert_ok!(PqKeys::validate_unsigned(
            TransactionSource::External,
            &matching
        ));
        assert_ok!(PqKeys::bind_h160_with_ec_signature(
            RuntimeOrigin::none(),
            h160,
            PqScheme::MlDsa65,
            public.to_vec().try_into().unwrap(),
            eth,
            pq.to_vec().try_into().unwrap(),
        ));
        assert_eq!(
            PqKeyOf::<Test>::get(&mapped).unwrap().public.as_slice(),
            public
        );
        // EVM call now passes origin check and transfers actual funds out of the recovered H160.
        let target_balance_before = Balances::free_balance(&target_mapped);
        assert_ok!(PqKeys::evm_call(
            RuntimeOrigin::signed(mapped),
            h160,
            target,
            vec![],
            U256::from(1_000_000_000_u64),
            21_000,
            1_000_000_000_u64.into(),
            None,
            vec![],
        ));
        assert!(Balances::free_balance(&target_mapped) > target_balance_before);
        // Replaying once both sides exist is rejected.
        assert_eq!(
            PqKeys::validate_unsigned(TransactionSource::External, &matching),
            Err(InvalidTransaction::Stale.into())
        );
        assert_noop!(
            PqKeys::bind_h160_with_ec_signature(
                RuntimeOrigin::none(),
                h160,
                PqScheme::MlDsa65,
                public.to_vec().try_into().unwrap(),
                eth,
                pq.to_vec().try_into().unwrap(),
            ),
            Error::<Test>::AlreadyBound
        );
    });

    // 2. Pre-existing native-only commitment during EcFrozen -> complete H160 side via proof.
    new_test_ext().execute_with(|| {
        let pair = pair();
        let h160 = address(&pair);
        let mapped = <Test as Config>::EvmAddressMapping::into_account_id(h160);
        let public = ml_dsa_65_public_from_seed(&[5; 32]);
        let commitment = key_commitment(KeyAlg::MlDsa65, &public);
        let other_commitment =
            key_commitment(KeyAlg::MlDsa65, &ml_dsa_65_public_from_seed(&[6; 32]));

        let target = H160::from_low_u64_be(9);
        let target_mapped = <Test as Config>::EvmAddressMapping::into_account_id(target);
        assert_ok!(Balances::force_set_balance(
            RuntimeOrigin::root(),
            mapped.clone(),
            1_000_000_000_000
        ));
        EcFrozen::<Test>::put(true);
        frame_system::Pallet::<Test>::inc_sufficients(&mapped);
        let sufficients_before = frame_system::Pallet::<Test>::sufficients(&mapped);
        PqCommitmentOf::<Test>::insert(&mapped, commitment);
        assert!(!PqKeys::ethereum_tx_allowed(&h160));

        let proof: BoundedVec<u8, MaxProofLen> =
            b"valid mock migration proof".to_vec().try_into().unwrap();

        let bad_call = Call::migrate_h160_with_commitment {
            address: h160,
            commitment: other_commitment,
            proof: proof.clone(),
        };
        assert_eq!(
            PqKeys::validate_unsigned(TransactionSource::External, &bad_call),
            Err(InvalidTransaction::Stale.into())
        );
        assert_noop!(
            PqKeys::migrate_h160_with_commitment(
                RuntimeOrigin::none(),
                h160,
                other_commitment,
                proof.clone(),
            ),
            Error::<Test>::AlreadyBound
        );

        let good_call = Call::migrate_h160_with_commitment {
            address: h160,
            commitment,
            proof: proof.clone(),
        };
        assert_ok!(PqKeys::validate_unsigned(
            TransactionSource::External,
            &good_call
        ));
        assert_ok!(PqKeys::migrate_h160_with_commitment(
            RuntimeOrigin::none(),
            h160,
            commitment,
            proof,
        ));
        assert_eq!(PqCommitmentOfH160::<Test>::get(h160), Some(commitment));
        assert_eq!(
            PqCommitmentAccountOfH160::<Test>::get(h160),
            Some(mapped.clone())
        );
        assert_eq!(PqCommitmentH160OfAccount::<Test>::get(&mapped), Some(h160));
        // Native account already had sufficients incremented; must not double-increment.
        assert_eq!(
            frame_system::Pallet::<Test>::sufficients(&mapped),
            sufficients_before
        );
        let target_balance_before = Balances::free_balance(&target_mapped);
        assert_ok!(PqKeys::evm_call(
            RuntimeOrigin::signed(mapped),
            h160,
            target,
            vec![],
            U256::from(1_000_000_000_u64),
            21_000,
            1_000_000_000_u64.into(),
            None,
            vec![],
        ));
        assert!(Balances::free_balance(&target_mapped) > target_balance_before);
        assert_eq!(
            PqKeys::validate_unsigned(TransactionSource::External, &good_call),
            Err(InvalidTransaction::Stale.into())
        );
    });
}
