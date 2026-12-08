//! Frozen EC authentication and direct PQ migration authorization at the Proxy precompile.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use bip32::secp256k1::elliptic_curve::sec1::ToEncodedPoint;
use codec::Encode;
use node_subtensor_runtime::{
    Address, BuildStorage, Executive, Runtime, RuntimeCall, RuntimeGenesisConfig, System,
    TxExtension, UncheckedExtrinsic, check_mortality, check_nonce, check_nonzero_sender,
    evm_origin, sudo_wrapper, transaction_payment_wrapper,
};
use pallet_evm::{AddressMapping, FeeCalculator};
use pallet_pq_keys::{
    PQ_TRANSACTION_CONTEXT, PqScheme, h160_bind_message, h160_bind_pq_payload,
    ml_dsa_65_public_from_seed, sign_ml_dsa_65,
};
use precompile_utils::solidity::encode_with_selector;
use sp_core::{Get, H160, H256, Pair, U256, ecdsa};
use sp_runtime::{generic::Era, traits::TransactionExtension};
use subtensor_precompiles::{PrecompileExt, ProxyPrecompile};
use subtensor_runtime_common::{AccountId, ProxyType, Signature, TaoBalance};

const PQ_SEED: [u8; 32] = [43; 32];
const BALANCE: TaoBalance = TaoBalance::new(1_000_000_000_000_000);
const TRANSFER: TaoBalance = TaoBalance::new(1_000_000_000);

fn h160(pair: &ecdsa::Pair) -> H160 {
    let public = bip32::secp256k1::PublicKey::from_sec1_bytes(&pair.public().0).unwrap();
    let uncompressed = public.to_encoded_point(false);
    H160::from_slice(
        &sp_core::keccak_256(
            uncompressed
                .as_bytes()
                .get(1..)
                .expect("uncompressed point"),
        )[12..],
    )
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

fn pq_signed(signer: AccountId, call: RuntimeCall) -> UncheckedExtrinsic {
    let extension = extension(0);
    let payload = (
        subtensor_hashed::MIGRATED_TX_DOMAIN,
        &signer,
        &call,
        &extension,
        extension.implicit().expect("implicit"),
    )
        .encode();
    let signature = sign_ml_dsa_65(&PQ_SEED, &payload, PQ_TRANSACTION_CONTEXT, &[7; 32])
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

fn bind_h160(pair: &ecdsa::Pair) -> UncheckedExtrinsic {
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
        &[8; 32],
    )
    .expect("real ML-DSA binding signature");
    UncheckedExtrinsic::new_bare(RuntimeCall::PqKeys(
        pallet_pq_keys::Call::bind_h160_with_ec_signature {
            address,
            scheme: PqScheme::MlDsa65,
            pq_public: public.to_vec().try_into().expect("bounded public key"),
            eth_signature: eth,
            pq_signature: pq.to_vec().try_into().expect("bounded signature"),
        },
    ))
}

fn proxy_input(real: &AccountId, destination: &AccountId) -> Vec<u8> {
    let transfer = RuntimeCall::Balances(pallet_balances::Call::transfer_allow_death {
        dest: destination.clone().into(),
        value: TRANSFER,
    });
    let selector = u32::from_be_bytes(
        sp_io::hashing::keccak_256(b"proxyCall(bytes32,uint8[],uint8[])")[..4]
            .try_into()
            .expect("selector length"),
    );
    encode_with_selector(
        selector,
        (
            H256::from_slice(real.as_ref()),
            vec![u8::from(ProxyType::Any)],
            transfer.encode(),
        ),
    )
}

fn ethereum_transact(pair: &ecdsa::Pair, target: H160, input: Vec<u8>) -> RuntimeCall {
    let chain_id = node_subtensor_runtime::ConfigurableChainId::get();
    let message = ethereum::LegacyTransactionMessage {
        nonce: U256::zero(),
        gas_price: <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
        gas_limit: U256::from(1_000_000),
        action: ethereum::TransactionAction::Call(target),
        value: U256::zero(),
        input,
        chain_id: Some(chain_id),
    };
    let signature = pair.sign_prehashed(message.hash().as_fixed_bytes());
    RuntimeCall::Ethereum(pallet_ethereum::Call::transact {
        transaction: ethereum::TransactionV3::Legacy(ethereum::LegacyTransaction {
            nonce: message.nonce,
            gas_price: message.gas_price,
            gas_limit: message.gas_limit,
            action: message.action,
            value: message.value,
            input: message.input,
            signature: ethereum::legacy::TransactionSignature::new(
                u64::from(signature.0[64])
                    .saturating_add(35)
                    .saturating_add(chain_id.saturating_mul(2)),
                H256::from_slice(&signature.0[..32]),
                H256::from_slice(&signature.0[32..64]),
            )
            .expect("valid EIP-155 signature"),
        }),
    })
}

// PROTECTED_REGRESSION: frozen EC EVM authorization cannot invoke a proxy while PQ authorization follows proxy rules; changes require explicit human approval.
#[test]
fn frozen_ec_transact_is_rejected_while_pq_proxy_call_dispatches() {
    let pair = ecdsa::Pair::from_seed(&[41; 32]);
    let source = h160(&pair);
    let mapped = AccountId::new(sp_io::hashing::blake2_256(
        &[b"evm:".as_slice(), source.as_bytes()].concat(),
    ));
    let real = AccountId::from([51; 32]);
    let destination = AccountId::from([52; 32]);
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig {
        balances: pallet_balances::GenesisConfig {
            balances: vec![(mapped.clone(), BALANCE), (real.clone(), BALANCE)],
            dev_accounts: None,
        },
        ..Default::default()
    }
    .build_storage()
    .expect("runtime genesis")
    .into();
    ext.execute_with(|| {
        let source = h160(&pair);
        let mapped = evm_origin::HashedAddressMapping::into_account_id(source);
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
        Executive::apply_extrinsic(bind_h160(&pair))
            .expect("binding applies")
            .expect("binding dispatches");
        assert_eq!(
            pallet_evm::Pallet::<Runtime>::account_basic(&source)
                .0
                .nonce,
            U256::zero()
        );
        pallet_subtensor_proxy::Pallet::<Runtime>::add_proxy_delegate(
            &real,
            mapped.clone(),
            ProxyType::Any,
            0,
        )
        .expect("Any proxy delegation");
        frame_support::assert_ok!(node_subtensor_runtime::PqKeys::set_ec_frozen(
            node_subtensor_runtime::RuntimeOrigin::root(),
            true
        ));

        let target = H160::from_low_u64_be(ProxyPrecompile::<Runtime>::INDEX);
        let input = proxy_input(&real, &destination);
        let classical =
            UncheckedExtrinsic::new_bare(ethereum_transact(&pair, target, input.clone()));
        // EC authorization is rejected before Ethereum dispatch; the EVM nonce stays unchanged.
        assert!(Executive::apply_extrinsic(classical).is_err());
        assert_eq!(
            pallet_evm::Pallet::<Runtime>::account_basic(&source)
                .0
                .nonce,
            U256::zero()
        );
        assert_eq!(
            node_subtensor_runtime::Balances::free_balance(&destination),
            0.into()
        );

        // The PQ migration signature authorizes evm_call. The precompile then uses the
        // mapped H160 account as delegate and its Any delegation permits this transfer.
        let pq = pq_signed(
            mapped.clone(),
            RuntimeCall::PqKeys(pallet_pq_keys::Call::evm_call {
                source,
                target,
                input,
                value: U256::zero(),
                gas_limit: 1_000_000,
                max_fee_per_gas: <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
                max_priority_fee_per_gas: None,
                access_list: vec![],
            }),
        );
        Executive::apply_extrinsic(pq)
            .expect("PQ transaction applies")
            .expect("Proxy precompile call dispatches");
        assert_eq!(
            node_subtensor_runtime::Balances::free_balance(&destination),
            TRANSFER
        );
        assert_eq!(
            pallet_subtensor_proxy::LastCallResult::<Runtime>::get(&real),
            Some(Ok(()))
        );
        assert_eq!(
            pallet_evm::Pallet::<Runtime>::account_basic(&source)
                .0
                .nonce,
            U256::from(2)
        );
        assert_eq!(System::account_nonce(&mapped), 2);
    });
}
