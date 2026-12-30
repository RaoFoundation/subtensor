//! Production Executive coverage for permanent PQ H160 authorization.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use bip32::secp256k1::elliptic_curve::sec1::ToEncodedPoint;
use codec::Encode;
use fp_self_contained::SelfContainedCall;
use node_subtensor_runtime::{
    Address, BuildStorage, Executive, Runtime, RuntimeCall, RuntimeGenesisConfig, System,
    TxExtension, UncheckedExtrinsic, check_mortality, check_nonce, check_nonzero_sender,
    evm_origin, evm_origin::EnsureAddressTruncatedNonZero, sudo_wrapper,
    transaction_payment_wrapper,
};
use pallet_evm::{AddressMapping, EnsureAddressOrigin, FeeCalculator};
use pallet_pq_keys::{
    PQ_TRANSACTION_CONTEXT, PqScheme, RotatingAccountBinder, h160_bind_message,
    h160_bind_pq_payload, ml_dsa_65_public_from_seed, sign_ml_dsa_65,
};
use sp_core::{H160, H256, Pair, U256, ecdsa};
use sp_runtime::{
    generic::Era,
    traits::{Get, TransactionExtension},
    transaction_validity::{InvalidTransaction, TransactionSource},
};
use subtensor_runtime_common::{AccountId, Signature, TaoBalance};

const PQ_SEED: [u8; 32] = [3; 32];
const BALANCE: TaoBalance = TaoBalance::new(1_000_000_000_000_000);

fn h160(pair: &ecdsa::Pair) -> H160 {
    let public = bip32::secp256k1::PublicKey::from_sec1_bytes(&pair.public().0).unwrap();
    let uncompressed = public.to_encoded_point(false);
    let hash = sp_core::keccak_256(uncompressed.as_bytes().get(1..).unwrap());
    H160::from_slice(hash.get(12..).unwrap())
}

fn new_test_ext(pair: &ecdsa::Pair) -> sp_io::TestExternalities {
    let address = h160(pair);
    let unbound = h160(&ecdsa::Pair::from_seed(&[20; 32]));
    let mut preimage = b"evm:".to_vec();
    preimage.extend_from_slice(unbound.as_bytes());
    let unbound_mapped = AccountId::from(sp_core::blake2_256(&preimage));
    let mut preimage = b"evm:".to_vec();
    preimage.extend_from_slice(address.as_bytes());
    let mapped = AccountId::from(sp_core::blake2_256(&preimage));
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig {
        balances: pallet_balances::GenesisConfig {
            balances: vec![(mapped, BALANCE), (unbound_mapped, BALANCE)],
            dev_accounts: None,
        },
        ..Default::default()
    }
    .build_storage()
    .expect("runtime genesis")
    .into();
    ext.execute_with(|| {
        System::set_block_number(1);
        let sudo = AccountId::new([10; 32]);
        pallet_sudo::Key::<Runtime>::put(&sudo);
        pallet_pq_keys::PqCommitmentOf::<Runtime>::insert(
            &sudo,
            pallet_pq_keys::key_commitment(
                pallet_pq_keys::KeyAlg::MlDsa65,
                &ml_dsa_65_public_from_seed(&[12; 32]),
            ),
        );
        pallet_evm_chain_id::ChainId::<Runtime>::put(964);
        pallet_evm::DisableWhitelistCheck::<Runtime>::put(true);
    });
    ext
}

fn extension(nonce: u32) -> TxExtension {
    (
        (
            check_nonzero_sender::CheckNonZeroSender::new(),
            frame_system::CheckSpecVersion::new(),
            frame_system::CheckTxVersion::new(),
            frame_system::CheckGenesis::new(),
            check_mortality::CheckMortality::from(Era::Immortal),
            check_nonce::CheckNonce::from(nonce),
            frame_system::CheckWeight::new(),
        ),
        (
            transaction_payment_wrapper::ChargeTransactionPaymentWrapper::new(TaoBalance::new(0)),
            sudo_wrapper::SudoTransactionExtension::new(),
            pallet_shield::CheckShieldedTxValidity::new(),
            pallet_subtensor::SubtensorTransactionExtension::new(),
            pallet_drand::drand_priority::DrandPriority::new(),
            pallet_pq_keys::CheckPqBinding::new(),
        ),
        frame_metadata_hash_extension::CheckMetadataHash::new(false),
    )
}

fn pq_signed(signer: AccountId, call: RuntimeCall, nonce: u32) -> UncheckedExtrinsic {
    let extension = extension(nonce);
    let payload = (
        subtensor_hashed::MIGRATED_TX_DOMAIN,
        &signer,
        &call,
        &extension,
        extension.implicit().expect("implicit"),
    )
        .encode();
    let signature = sign_ml_dsa_65(
        &PQ_SEED,
        &payload,
        PQ_TRANSACTION_CONTEXT,
        &[nonce as u8; 32],
    )
    .expect("real ML-DSA signature");
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(signer.clone()),
        Signature::PqMlDsa65 {
            signer,
            sig: signature.to_vec().try_into().expect("bounded signature"),
        },
        extension,
    )
}

fn ethereum_call(pair: &ecdsa::Pair, nonce: u64) -> RuntimeCall {
    let message = ethereum::LegacyTransactionMessage {
        nonce: U256::from(nonce),
        gas_price: <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
        gas_limit: U256::from(21_000),
        action: ethereum::TransactionAction::Call(H160::repeat_byte(2)),
        value: U256::zero(),
        input: Default::default(),
        chain_id: Some(node_subtensor_runtime::ConfigurableChainId::get()),
    };
    let signature = pair.sign_prehashed(message.hash().as_fixed_bytes());
    let recovery_id = u64::from(*signature.0.get(64).unwrap());
    let chain_id = node_subtensor_runtime::ConfigurableChainId::get()
        .checked_mul(2)
        .and_then(|value| value.checked_add(35))
        .and_then(|value| value.checked_add(recovery_id))
        .unwrap();
    RuntimeCall::Ethereum(pallet_ethereum::Call::transact {
        transaction: ethereum::TransactionV3::Legacy(ethereum::LegacyTransaction {
            nonce: message.nonce,
            gas_price: message.gas_price,
            gas_limit: message.gas_limit,
            action: message.action,
            value: message.value,
            input: message.input,
            signature: ethereum::legacy::TransactionSignature::new(
                chain_id,
                H256::from_slice(signature.0.get(..32).unwrap()),
                H256::from_slice(signature.0.get(32..64).unwrap()),
            )
            .unwrap(),
        }),
    })
}

fn evm_call(source: H160, target: H160, value: U256) -> RuntimeCall {
    RuntimeCall::PqKeys(pallet_pq_keys::Call::evm_call {
        source,
        target,
        input: vec![],
        value,
        gas_limit: 100_000,
        max_fee_per_gas: <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
        max_priority_fee_per_gas: None,
        access_list: vec![],
    })
}

fn bind(pair: &ecdsa::Pair) -> UncheckedExtrinsic {
    let address = h160(pair);
    let public = ml_dsa_65_public_from_seed(&PQ_SEED);
    let genesis: [u8; 32] = System::block_hash(0).into();
    let message = h160_bind_message(&genesis, &address, &public);
    let mut prefixed = b"\x19Ethereum Signed Message:\n".to_vec();
    prefixed.extend_from_slice(message.len().to_string().as_bytes());
    prefixed.extend_from_slice(&message);
    let eth = pair.sign_prehashed(&sp_core::keccak_256(&prefixed)).0;
    let pq = sign_ml_dsa_65(
        &PQ_SEED,
        &h160_bind_pq_payload(&genesis, &address),
        PQ_TRANSACTION_CONTEXT,
        &[2; 32],
    )
    .unwrap();
    UncheckedExtrinsic::new_bare(RuntimeCall::PqKeys(
        pallet_pq_keys::Call::bind_h160_with_ec_signature {
            address,
            scheme: PqScheme::MlDsa65,
            pq_public: public.to_vec().try_into().unwrap(),
            eth_signature: eth,
            pq_signature: pq.to_vec().try_into().unwrap(),
        },
    ))
}

fn ethereum_source(call: &pallet_ethereum::Call<Runtime>) -> H160 {
    let pallet_ethereum::Call::transact { transaction } = call else {
        unreachable!()
    };
    let ethereum::TransactionV3::Legacy(transaction) = transaction else {
        panic!("expected a legacy transaction")
    };
    let mut signature = [0; 65];
    signature[..32].copy_from_slice(&transaction.signature.r()[..]);
    signature[32..64].copy_from_slice(&transaction.signature.s()[..]);
    signature[64] = transaction.signature.standard_v();
    let message = ethereum::LegacyTransactionMessage::from(transaction.clone()).hash();
    let Ok(public) = sp_io::crypto::secp256k1_ecdsa_recover(&signature, message.as_fixed_bytes())
    else {
        panic!("valid fixture signature")
    };
    H160::from_slice(&sp_io::hashing::keccak_256(&public)[12..])
}

fn assert_ethereum_allowed(call: RuntimeCall, expected: Option<u8>) {
    assert_ethereum_allowed_at(call, expected, None);
}

fn assert_ethereum_allowed_at(call: RuntimeCall, expected: Option<u8>, nonce: Option<u32>) {
    let RuntimeCall::Ethereum(ethereum) = &call else {
        panic!("expected an Ethereum transaction");
    };
    // Recover the source through the underlying pallet so negative runtime-hook
    // results can still be checked in validation and pre-dispatch.
    let source = ethereum_source(ethereum);
    let info = frame_support::dispatch::GetDispatchInfo::get_dispatch_info(&call);
    let len = call.encoded_size();
    let actual = call.validate_self_contained(&source, &info, len).unwrap();
    if let Some(code) = expected {
        assert_eq!(
            call.check_self_contained().unwrap(),
            Err(InvalidTransaction::Custom(code).into())
        );
        assert_eq!(actual, Err(InvalidTransaction::Custom(code).into()));
        assert_eq!(
            call.pre_dispatch_self_contained(&source, &info, len)
                .unwrap(),
            Err(InvalidTransaction::Custom(code).into())
        );
    } else {
        assert_eq!(call.check_self_contained().unwrap(), Ok(source));
        assert!(
            actual.is_ok(),
            "Ethereum validation unexpectedly failed: {actual:?}"
        );
        // A direct pre-dispatch fixture uses the nonce expected after an earlier
        // transaction; ordinary admission validates first and then pre-dispatches.
        if let Some(nonce) = nonce {
            pallet_evm::AccountNonces::<Runtime>::insert(
                evm_origin::HashedAddressMapping::into_account_id(source),
                nonce,
            );
        }
        let pre = call
            .pre_dispatch_self_contained(&source, &info, len)
            .unwrap();
        assert!(
            pre.is_ok(),
            "Ethereum pre-dispatch unexpectedly failed: {pre:?}"
        );
    }
}

#[test]
fn bound_and_frozen_ethereum_transactions_are_rejected_in_both_phases() {
    let pair = ecdsa::Pair::from_seed(&[19; 32]);
    new_test_ext(&pair).execute_with(|| {
        let address = h160(&pair);
        assert_ethereum_allowed(ethereum_call(&pair, 0), None);
        let migration = bind(&pair);
        Executive::validate_transaction(
            TransactionSource::External,
            migration.clone(),
            System::parent_hash(),
        )
        .unwrap();
        Executive::apply_extrinsic(migration).unwrap().unwrap();
        let mapped = evm_origin::HashedAddressMapping::into_account_id(address);
        assert_eq!(
            pallet_pq_keys::PqKeyOf::<Runtime>::get(&mapped)
                .unwrap()
                .public,
            ml_dsa_65_public_from_seed(&PQ_SEED).to_vec()
        );
        assert_ethereum_allowed(ethereum_call(&pair, 0), Some(220));
        assert!(
            EnsureAddressTruncatedNonZero::try_address_origin(
                &address,
                node_subtensor_runtime::RuntimeOrigin::signed(mapped)
            )
            .is_err()
        );

        let unbound = ecdsa::Pair::from_seed(&[20; 32]);
        assert_ethereum_allowed_at(ethereum_call(&unbound, 0), None, None);
        frame_support::assert_ok!(node_subtensor_runtime::PqKeys::set_ec_frozen(
            node_subtensor_runtime::RuntimeOrigin::root(),
            true
        ));
        // The freeze only stops value movement: a zero-value classical transaction
        // stays admissible (value-carrying ones get 221, see pq_evm_freeze_scope).
        assert_ethereum_allowed_at(ethereum_call(&unbound, 0), None, None);
        assert_ethereum_allowed(ethereum_call(&pair, 0), Some(220));
    });
}

#[test]
fn pq_evm_call_transfers_to_h160_and_ss58_while_frozen_and_replays_fail() {
    let pair = ecdsa::Pair::from_seed(&[19; 32]);
    new_test_ext(&pair).execute_with(|| {
        let source = h160(&pair);
        let mapped = evm_origin::HashedAddressMapping::into_account_id(source);
        let target = H160::repeat_byte(0x42);
        let target_account = evm_origin::HashedAddressMapping::into_account_id(target);
        Executive::apply_extrinsic(bind(&pair)).unwrap().unwrap();
        let value = U256::from(1_000_000_000_000_000_000_u64);
        assert_noop_wrong_origin(source, target, value);
        let signed = pq_signed(mapped.clone(), evm_call(source, target, value), 0);
        Executive::validate_transaction(
            TransactionSource::External,
            signed.clone(),
            System::parent_hash(),
        )
        .unwrap();
        Executive::apply_extrinsic(signed.clone()).unwrap().unwrap();
        assert_eq!(
            node_subtensor_runtime::Balances::free_balance(&target_account),
            TaoBalance::new(1_000_000_000)
        );
        assert_eq!(System::account_nonce(&mapped), 2);
        assert_eq!(
            Executive::validate_transaction(
                TransactionSource::External,
                signed,
                System::parent_hash()
            ),
            Err(InvalidTransaction::Stale.into())
        );
        assert!(
            EnsureAddressTruncatedNonZero::try_address_origin(
                &source,
                node_subtensor_runtime::RuntimeOrigin::signed(mapped.clone())
            )
            .is_err()
        );

        frame_support::assert_ok!(node_subtensor_runtime::PqKeys::set_ec_frozen(
            node_subtensor_runtime::RuntimeOrigin::root(),
            true
        ));
        let frozen = pq_signed(mapped.clone(), evm_call(source, target, value), 2);
        Executive::apply_extrinsic(frozen).unwrap().unwrap();
        assert_eq!(
            node_subtensor_runtime::Balances::free_balance(&target_account),
            TaoBalance::new(2_000_000_000)
        );

        let native = AccountId::from([0x55; 32]);
        let mut data = sp_io::hashing::keccak_256(b"transfer(bytes32)")[..4].to_vec();
        data.extend_from_slice(native.as_ref());
        let precompile = H160::from_low_u64_be(2048);
        let native_transfer = pq_signed(
            mapped,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::evm_call {
                source,
                target: precompile,
                input: data,
                value,
                gas_limit: 200_000,
                max_fee_per_gas: <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
                max_priority_fee_per_gas: None,
                access_list: vec![],
            }),
            4,
        );
        Executive::apply_extrinsic(native_transfer)
            .unwrap()
            .unwrap();
        assert_eq!(
            node_subtensor_runtime::Balances::free_balance(native),
            TaoBalance::new(1_000_000_000)
        );
    });
}

fn assert_noop_wrong_origin(source: H160, target: H160, value: U256) {
    let unbound = ecdsa::Pair::from_seed(&[21; 32]);
    let unbound_source = h160(&unbound);
    let unbound_account = evm_origin::HashedAddressMapping::into_account_id(unbound_source);
    let unbound_call = evm_call(unbound_source, target, value);
    let xt = pq_signed(unbound_account.clone(), unbound_call, 0);
    assert_eq!(
        Executive::validate_transaction(TransactionSource::External, xt, System::parent_hash()),
        Err(InvalidTransaction::BadProof.into())
    );

    let other_pair = ecdsa::Pair::from_seed(&[22; 32]);
    let other = evm_origin::HashedAddressMapping::into_account_id(h160(&other_pair));
    node_subtensor_runtime::Balances::force_set_balance(
        node_subtensor_runtime::RuntimeOrigin::root(),
        sp_runtime::MultiAddress::Id(other.clone()),
        BALANCE,
    )
    .unwrap();
    Executive::apply_extrinsic(bind(&other_pair))
        .unwrap()
        .unwrap();
    let wrong_origin = pq_signed(other, evm_call(source, target, value), 0);
    let dispatch = Executive::apply_extrinsic(wrong_origin).unwrap();
    assert_eq!(dispatch.unwrap_err(), sp_runtime::DispatchError::BadOrigin);
    assert_eq!(
        node_subtensor_runtime::PqKeys::evm_call(
            node_subtensor_runtime::RuntimeOrigin::signed(unbound_account),
            unbound_source,
            target,
            vec![],
            value,
            100_000,
            <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
            None,
            vec![],
        ),
        Err(pallet_pq_keys::Error::<Runtime>::UnboundH160.into())
    );
}

#[test]
fn migrated_h160_blocks_legacy_ethereum_and_authorizes_rotating_evm_call_during_freeze() {
    use codec::Decode;
    use frame_support::traits::Currency;
    use sp_core::sr25519;
    use subtensor_hashed::{Descriptor, Scheme, SignerAddress};

    const MNEMONIC: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let receipt =
        include_bytes!("../../../pallets/pq-keys/src/fixtures/r0-hashed-v1-evm-succinct.borsh");
    let raw_desc =
        include_bytes!("../../../pallets/pq-keys/src/fixtures/r0-hashed-v1-evm-descriptor.bin");
    let journal =
        include_bytes!("../../../pallets/pq-keys/src/fixtures/r0-hashed-v1-evm-journal.bin");
    let descriptor = Descriptor::decode(&mut &raw_desc[..]).expect("fixture V1 descriptor");
    let source = H160::from_slice(&journal[..20]);
    let genesis = H256::from_slice(&journal[54..]);
    let bip39_seed = bittensor_core::keys::bip39_seed_from_mnemonic(MNEMONIC, "").unwrap();
    let path = bittensor_core::keys::default_evm_path(0).unwrap();
    let rotating_seed =
        bittensor_core::keys::derive_evm_hashed_v1_seed(&bip39_seed, &path).unwrap();
    let eoa_priv =
        bittensor_core::keys::evm_private_key_from_mnemonic(MNEMONIC, None, "m/44'/60'/0'/0/0")
            .unwrap();
    let eoa_pair = ecdsa::Pair::from_seed_slice(eoa_priv.as_slice()).unwrap();
    assert_eq!(h160(&eoa_pair), source);

    new_test_ext(&eoa_pair).execute_with(|| {
        frame_system::BlockHash::<Runtime>::insert(0u32, genesis);
        let mapped = evm_origin::HashedAddressMapping::into_account_id(source);
        let _ = node_subtensor_runtime::Balances::make_free_balance_be(&mapped, BALANCE);
        frame_support::assert_ok!(node_subtensor_runtime::PqKeys::set_ec_frozen(
            node_subtensor_runtime::RuntimeOrigin::root(),
            true
        ));
        let migration = UncheckedExtrinsic::new_bare(RuntimeCall::PqKeys(
            pallet_pq_keys::Call::migrate_h160_with_proof {
                address: source,
                descriptor,
                proof: receipt.to_vec().try_into().unwrap(),
            },
        ));
        assert_eq!(
            Executive::apply_extrinsic(migration),
            Err(InvalidTransaction::BadProof.into())
        );
        frame_support::assert_ok!(
            <Runtime as pallet_pq_keys::Config>::RotatingAccountBinder::bind_rotating_in_place(
                &mapped, descriptor
            )
        );
        pallet_pq_keys::MigratedAccounts::<Runtime>::insert(&mapped, ());
        if source.as_bytes() != &AsRef::<[u8; 32]>::as_ref(&mapped)[..20] {
            pallet_pq_keys::BindingH160OfAccount::<Runtime>::insert(&mapped, source);
        }
        pallet_pq_keys::MigratedH160::<Runtime>::insert(source, &mapped);
        // Migrated H160 blocks legacy Ethereum ECDSA with Custom(220) both during and after freeze.
        assert_ethereum_allowed(ethereum_call(&eoa_pair, 0), Some(220));
        assert!(
            EnsureAddressTruncatedNonZero::try_address_origin(
                &source,
                node_subtensor_runtime::RuntimeOrigin::signed(mapped.clone())
            )
            .is_err()
        );
        // Rotating V1 wallet drives PqKeys::evm_call while EcFrozen == true.
        let target = H160::repeat_byte(0x43);
        let target_account = evm_origin::HashedAddressMapping::into_account_id(target);
        let call = evm_call(source, target, U256::from(1_000_000_000_000_000_000_u64));
        let kp = bittensor_core::keys::Keypair::from_migrated_seed(
            &rotating_seed,
            *mapped.as_ref(),
            bittensor_core::keys::CRYPTO_HASHED,
            42,
        )
        .expect("migrated V1 keypair");
        let ext = extension(0);
        let payload = (&call, &ext, ext.implicit().expect("implicit")).encode();
        let proof_bytes = kp
            .at_generation(0)
            .expect("gen 0")
            .sign_authorization(&payload)
            .expect("sign_authorization");
        let proof = subtensor_hashed::Proof::decode(&mut &proof_bytes[..]).expect("proof");
        let addr = SignerAddress {
            version: 1,
            account: *mapped.as_ref(),
            scheme: Scheme::Sr25519,
            generation: proof.generation,
            public_key: proof.public_key,
            next_commitment: proof.next_commitment,
        };
        let xt = UncheckedExtrinsic::new_signed(
            call,
            Address::Raw(addr.encode()),
            Signature::Sr25519(sr25519::Signature::from_raw(proof.signature)),
            ext,
        );
        Executive::apply_extrinsic(xt).unwrap().unwrap();
        assert_eq!(
            node_subtensor_runtime::Balances::free_balance(&target_account),
            TaoBalance::new(1_000_000_000)
        );
        // Unfreezing still keeps migrated H160 blocked from legacy Ethereum ECDSA (Custom(220)).
        frame_support::assert_ok!(node_subtensor_runtime::PqKeys::set_ec_frozen(
            node_subtensor_runtime::RuntimeOrigin::root(),
            false
        ));
        assert_ethereum_allowed(ethereum_call(&eoa_pair, 0), Some(220));
    });
}
