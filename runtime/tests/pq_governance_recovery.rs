//! End-to-end production Executive coverage for root-only PQ governance recovery:
//! lost-seed accounts after EC freeze, Safes / EVM contracts, and EvmAlias / HashedAccounts.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use codec::Encode;
use fp_self_contained::SelfContainedCall;
use frame_support::{assert_noop, traits::Currency};
use node_subtensor_runtime::{
    Address, Balances, BuildStorage, Executive, HashedAccounts, PqKeys, Proxy, Runtime,
    RuntimeCall, RuntimeGenesisConfig, RuntimeOrigin, System, TxExtension, UncheckedExtrinsic,
    check_mortality, check_nonce, check_nonzero_sender, evm_origin, sudo_wrapper,
    transaction_payment_wrapper,
};
use pallet_evm::{AddressMapping, FeeCalculator};
use pallet_pq_keys::{
    KeyAlg, KeyCommitment, PQ_TRANSACTION_CONTEXT, PqScheme, RecoveryTarget,
    derive_slh_dsa_shake_128s_seed, ml_dsa_65_public_from_seed, sign_ml_dsa_65,
    sign_slh_dsa_shake_128s,
};
use sp_core::{H160, H256, Pair, U256, ecdsa, sr25519};
use sp_runtime::{
    generic::Era,
    traits::{Get, TransactionExtension},
    transaction_validity::{InvalidTransaction, TransactionSource},
};
use subtensor_hashed::{Descriptor, Scheme, SignerAddress, account_id, key_commitment};
use subtensor_pq_consensus::PqConsensusScheme as _;
use subtensor_runtime_common::{AccountId, ProxyType, Signature, TaoBalance};

const BALANCE: TaoBalance = TaoBalance::new(10_000_000_000_000_000);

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

fn new_ext(sudo_key: AccountId) -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig {
        sudo: pallet_sudo::GenesisConfig {
            key: Some(sudo_key),
        },
        ..Default::default()
    }
    .build_storage()
    .expect("runtime genesis")
    .into();
    ext.execute_with(|| {
        System::set_block_number(1);
        pallet_evm_chain_id::ChainId::<Runtime>::put(964);
        pallet_evm::DisableWhitelistCheck::<Runtime>::put(true);
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
    });
    ext
}

fn ml_dsa_signed(
    signer: AccountId,
    seed: &[u8; 32],
    call: RuntimeCall,
    nonce: u32,
) -> UncheckedExtrinsic {
    let ext = extension(nonce);
    let payload = (
        subtensor_hashed::MIGRATED_TX_DOMAIN,
        &signer,
        &call,
        &ext,
        ext.implicit().expect("implicit"),
    )
        .encode();
    let sig = sign_ml_dsa_65(seed, &payload, PQ_TRANSACTION_CONTEXT, &[nonce as u8; 32])
        .expect("ML-DSA signature");
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(signer.clone()),
        Signature::PqMlDsa65 {
            signer,
            sig: sig.to_vec().try_into().expect("bounded sig"),
        },
        ext,
    )
}

fn slh_signed(
    signer: AccountId,
    seed: &[u8; 32],
    call: RuntimeCall,
    nonce: u32,
) -> UncheckedExtrinsic {
    let ext = extension(nonce);
    let payload = (
        subtensor_hashed::MIGRATED_TX_DOMAIN,
        &signer,
        &call,
        &ext,
        ext.implicit().expect("implicit"),
    )
        .encode();
    let slh_seed = derive_slh_dsa_shake_128s_seed(seed);
    let sig = sign_slh_dsa_shake_128s(&slh_seed, &payload, PQ_TRANSACTION_CONTEXT)
        .expect("SLH signature");
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(signer.clone()),
        Signature::PqSlhDsaShake128s {
            signer,
            sig: sig.to_vec().try_into().expect("bounded sig"),
        },
        ext,
    )
}

fn sr25519_signed(pair: &sr25519::Pair, call: RuntimeCall, nonce: u32) -> UncheckedExtrinsic {
    let signer = AccountId::from(pair.public());
    let ext = extension(nonce);
    let payload = (&call, &ext, ext.implicit().expect("implicit")).encode();
    UncheckedExtrinsic::new_signed(
        call,
        Address::Id(signer),
        Signature::Sr25519(pair.sign(&payload)),
        ext,
    )
}

fn bind_sudo_ml_dsa(sudo: &AccountId, seed: &[u8; 32]) {
    let pub_key = ml_dsa_65_public_from_seed(seed);
    pallet_pq_keys::PqKeyOf::<Runtime>::insert(
        sudo,
        pallet_pq_keys::BoundPqKey {
            scheme: PqScheme::MlDsa65,
            public: pub_key.to_vec().try_into().expect("bounded"),
        },
    );
    frame_system::Pallet::<Runtime>::inc_sufficients(sudo);
}

fn sudo_call(sudo: &AccountId, sudo_seed: &[u8; 32], inner: RuntimeCall) {
    let call = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
        call: Box::new(inner),
    });
    let nonce = System::account_nonce(sudo);
    let xt = ml_dsa_signed(sudo.clone(), sudo_seed, call, nonce);
    Executive::apply_extrinsic(xt)
        .expect("sudo extrinsic valid")
        .expect("sudo dispatches");
}

fn register_hashed(descriptor: impl Into<pallet_hashed_accounts::RegistrationDescriptor>) {
    let sponsor_pair = sr25519::Pair::from_seed(&[0x90; 32]);
    let sponsor = AccountId::from(sponsor_pair.public());
    let _ = Balances::make_free_balance_be(&sponsor, BALANCE);
    let call = RuntimeCall::HashedAccounts(pallet_hashed_accounts::Call::register {
        descriptor: descriptor.into(),
    });
    let xt = sr25519_signed(&sponsor_pair, call, System::account_nonce(&sponsor));
    Executive::apply_extrinsic(xt)
        .expect("registration valid")
        .expect("registration dispatches");
}

fn pq_evm_call(source: H160, target: H160, input: Vec<u8>, value: U256) -> RuntimeCall {
    RuntimeCall::PqKeys(pallet_pq_keys::Call::evm_call {
        source,
        target,
        input,
        value,
        gas_limit: 200_000,
        max_fee_per_gas: <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
        max_priority_fee_per_gas: None,
        access_list: vec![],
    })
}

fn ethereum_legacy_tx(pair: &ecdsa::Pair, nonce: u64) -> RuntimeCall {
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

fn ecdsa_h160(pair: &ecdsa::Pair) -> H160 {
    use bip32::secp256k1::elliptic_curve::sec1::ToEncodedPoint;
    let public = bip32::secp256k1::PublicKey::from_sec1_bytes(&pair.public().0).unwrap();
    let uncompressed = public.to_encoded_point(false);
    let hash = sp_core::keccak_256(uncompressed.as_bytes().get(1..).unwrap());
    H160::from_slice(hash.get(12..).unwrap())
}

// Runtime bytecode that stores `CALLER` (msg.sender) into storage slot 0 and stops:
// CALLER (0x33), PUSH1 0x00 (0x60 0x00), SSTORE (0x55), STOP (0x00).
fn caller_recorder_bytecode() -> Vec<u8> {
    vec![0x33, 0x60, 0x00, 0x55, 0x00]
}

// Runtime bytecode mimicking Gnosis Safe's `require(msg.sender == address(this))`:
// 0: CALLER (0x33), 1: ADDRESS (0x30), 2: EQ (0x14), 3: PUSH1 0x0b (0x60 0x0b), 5: JUMPI (0x57),
// 6: PUSH1 0x00, 8: PUSH1 0x00, 10: REVERT (0xfd),
// 11: JUMPDEST (0x5b), 12: PUSH1 0x01, 14: PUSH1 0x00, 16: SSTORE (0x55), 17: STOP (0x00).
fn self_authorized_safe_bytecode() -> Vec<u8> {
    vec![
        0x33, 0x30, 0x14, 0x60, 0x0b, 0x57, 0x60, 0x00, 0x60, 0x00, 0xfd, 0x5b, 0x60, 0x01, 0x60,
        0x00, 0x55, 0x00,
    ]
}

// Lost-seed native accounts and frozen P-384 commitments must recover via root governance during EC freeze.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn governance_recover_restores_lost_seed_native_and_frozen_p384_accounts_during_freeze() {
    let sudo_pair = sr25519::Pair::from_seed(&[0x01; 32]);
    let sudo = AccountId::from(sudo_pair.public());
    let sudo_seed = [0x02; 32];
    let lost_pair = sr25519::Pair::from_seed(&[0x11; 32]);
    let lost = AccountId::from(lost_pair.public());
    let p384_account = AccountId::new([0x12; 32]);
    let recipient = AccountId::new([0x13; 32]);

    new_ext(sudo.clone()).execute_with(|| {
        bind_sudo_ml_dsa(&sudo, &sudo_seed);
        let _ = Balances::make_free_balance_be(&lost, BALANCE);
        let _ = Balances::make_free_balance_be(&p384_account, BALANCE);
        let _ = Balances::make_free_balance_be(&recipient, TaoBalance::new(1_000_000_000));

        // Put a P-384 rolling commitment on p384_account before freezing.
        pallet_pq_keys::PqCommitmentOf::<Runtime>::insert(
            &p384_account,
            KeyCommitment {
                alg: KeyAlg::P384Rolling,
                hash: H256::repeat_byte(0x55),
            },
        );
        frame_system::Pallet::<Runtime>::inc_sufficients(&p384_account);

        // Enable EcFrozen using the PQ-bound Sudo key.
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::set_ec_frozen { frozen: true }),
        );
        assert!(pallet_pq_keys::EcFrozen::<Runtime>::get());

        // Classical Sr25519 transaction from lost-seed account is rejected while frozen.
        let transfer = RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
            dest: Address::Id(recipient.clone()),
            value: TaoBalance::new(1_000_000_000),
        });
        assert!(
            Executive::apply_extrinsic(sr25519_signed(&lost_pair, transfer.clone(), 0)).is_err()
        );

        // Non-root cannot invoke governance_recover.
        let ml_seed1 = [0x21; 32];
        let ml_pub1: frame_support::BoundedVec<u8, _> = ml_dsa_65_public_from_seed(&ml_seed1)
            .to_vec()
            .try_into()
            .unwrap();
        assert_noop!(
            PqKeys::governance_recover(
                RuntimeOrigin::signed(lost.clone()),
                RecoveryTarget::Native(lost.clone()),
                PqScheme::MlDsa65,
                ml_pub1.clone(),
            ),
            sp_runtime::DispatchError::BadOrigin
        );

        // Sudo recovers the lost-seed account to ML-DSA-65 during EC freeze.
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::governance_recover {
                target: RecoveryTarget::Native(lost.clone()),
                scheme: PqScheme::MlDsa65,
                pq_public: ml_pub1,
            }),
        );

        // Recovered account transfers funds with its new ML-DSA-65 key during EC freeze.
        let before = Balances::free_balance(&recipient);
        Executive::apply_extrinsic(ml_dsa_signed(lost.clone(), &ml_seed1, transfer.clone(), 0))
            .expect("recovered ML-DSA valid")
            .expect("recovered ML-DSA transfer dispatches");
        assert_eq!(
            Balances::free_balance(&recipient),
            before + TaoBalance::new(1_000_000_000)
        );

        // Root can replace the key with SLH-DSA-SHAKE-128s; old ML-DSA key is immediately rejected.
        let slh_seed_raw = [0x22; 32];
        let slh_pub: frame_support::BoundedVec<u8, _> =
            subtensor_pq_consensus::SlhDsaShake128s::public_from_seed(
                &derive_slh_dsa_shake_128s_seed(&slh_seed_raw),
            )
            .unwrap()
            .try_into()
            .unwrap();
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::governance_recover {
                target: RecoveryTarget::Native(lost.clone()),
                scheme: PqScheme::SlhDsaShake128s,
                pq_public: slh_pub.clone(),
            }),
        );
        assert!(
            Executive::apply_extrinsic(ml_dsa_signed(lost.clone(), &ml_seed1, transfer.clone(), 1))
                .is_err()
        );
        Executive::apply_extrinsic(slh_signed(lost.clone(), &slh_seed_raw, transfer.clone(), 1))
            .expect("recovered SLH valid")
            .expect("recovered SLH transfer dispatches");

        // Recovering a frozen P-384 commitment clears PqCommitmentOf and enables PQ spending.
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::governance_recover {
                target: RecoveryTarget::Native(p384_account.clone()),
                scheme: PqScheme::SlhDsaShake128s,
                pq_public: slh_pub,
            }),
        );
        assert!(!pallet_pq_keys::PqCommitmentOf::<Runtime>::contains_key(
            &p384_account
        ));
        Executive::apply_extrinsic(slh_signed(p384_account, &slh_seed_raw, transfer, 0))
            .expect("recovered P-384 account valid")
            .expect("recovered P-384 transfer dispatches");
    });
}

// Governance-recovered Safes / EVM contracts must preserve bytecode and execute PqKeys::evm_call
// (including external ERC-20/vault calls and self-authorized Safe admin calls) without hitting EIP-3607,
// while non-recovered contracts remain blocked by EIP-3607 and precompiles are rejected.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn governance_recover_enables_safe_contract_recovery_and_preserves_eip3607_for_other_contracts() {
    let sudo_pair = sr25519::Pair::from_seed(&[0x03; 32]);
    let sudo = AccountId::from(sudo_pair.public());
    let sudo_seed = [0x04; 32];

    let safe_addr = H160::repeat_byte(0x5a);
    let other_contract = H160::repeat_byte(0x5b);
    let vault_addr = H160::repeat_byte(0x5c);
    let rescue_recipient = AccountId::new([0x5d; 32]);

    new_ext(sudo.clone()).execute_with(|| {
        bind_sudo_ml_dsa(&sudo, &sudo_seed);
        let safe_mapped = evm_origin::HashedAddressMapping::into_account_id(safe_addr);
        let other_mapped = evm_origin::HashedAddressMapping::into_account_id(other_contract);
        let _ = Balances::make_free_balance_be(&safe_mapped, BALANCE);
        let _ = Balances::make_free_balance_be(&other_mapped, BALANCE);
        let _ = Balances::make_free_balance_be(&rescue_recipient, TaoBalance::new(1_000_000_000));

        // Deploy Safe-like contract, a second non-recovered contract, and a target vault contract.
        let safe_code = self_authorized_safe_bytecode();
        pallet_evm::AccountCodes::<Runtime>::insert(safe_addr, safe_code.clone());
        pallet_evm::AccountCodes::<Runtime>::insert(other_contract, safe_code.clone());
        pallet_evm::AccountCodes::<Runtime>::insert(vault_addr, caller_recorder_bytecode());
        let existing_slot = H256::repeat_byte(0x99);
        let existing_val = H256::repeat_byte(0x77);
        pallet_evm::AccountStorages::<Runtime>::insert(safe_addr, existing_slot, existing_val);

        // Enable EcFrozen.
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::set_ec_frozen { frozen: true }),
        );

        let safe_pq_seed = [0x31; 32];
        let safe_pq_pub: frame_support::BoundedVec<u8, _> =
            ml_dsa_65_public_from_seed(&safe_pq_seed)
                .to_vec()
                .try_into()
                .unwrap();

        // Precompile H160s must be rejected by governance_recover.
        for precompile in [H160::from_low_u64_be(1), H160::from_low_u64_be(0x0800)] {
            assert_noop!(
                PqKeys::governance_recover(
                    RuntimeOrigin::root(),
                    RecoveryTarget::H160(precompile),
                    PqScheme::MlDsa65,
                    safe_pq_pub.clone(),
                ),
                pallet_pq_keys::Error::<Runtime>::IncompatibleEvmMapping
            );
        }

        // Recover the Safe contract via root governance.
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::governance_recover {
                target: RecoveryTarget::H160(safe_addr),
                scheme: PqScheme::MlDsa65,
                pq_public: safe_pq_pub,
            }),
        );

        // Safe bytecode and storage must remain completely intact.
        assert_eq!(
            pallet_evm::AccountCodes::<Runtime>::get(safe_addr),
            safe_code
        );
        assert_eq!(
            pallet_evm::AccountStorages::<Runtime>::get(safe_addr, existing_slot),
            existing_val
        );

        // 1. Safe can transfer native TAO from its mapped account.
        let before = Balances::free_balance(&rescue_recipient);
        let native_transfer = RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
            dest: Address::Id(rescue_recipient.clone()),
            value: TaoBalance::new(2_000_000_000),
        });
        Executive::apply_extrinsic(ml_dsa_signed(
            safe_mapped.clone(),
            &safe_pq_seed,
            native_transfer,
            0,
        ))
        .expect("Safe native tx valid")
        .expect("Safe native transfer dispatches");
        assert_eq!(
            Balances::free_balance(&rescue_recipient),
            before + TaoBalance::new(2_000_000_000)
        );

        // 2. Safe can call an external contract (e.g. ERC-20 transfer) via PqKeys::evm_call
        //    with msg.sender == safe_addr (passing EIP-3607 via allow_contract_origin).
        Executive::apply_extrinsic(ml_dsa_signed(
            safe_mapped.clone(),
            &safe_pq_seed,
            pq_evm_call(safe_addr, vault_addr, vec![], U256::zero()),
            1,
        ))
        .expect("Safe evm_call valid")
        .expect("Safe evm_call to vault dispatches");
        let mut expected_caller = [0u8; 32];
        expected_caller[12..].copy_from_slice(safe_addr.as_bytes());
        assert_eq!(
            pallet_evm::AccountStorages::<Runtime>::get(vault_addr, H256::zero()),
            H256::from(expected_caller)
        );

        // 3. Safe can self-call (msg.sender == address(this), e.g. Safe.swapOwner / enableModule).
        // Frontier's NoncePreservingAccountProvider advances the mapped account's nonce in addition
        // to the outer extrinsic nonce, so read the current on-chain nonce.
        let self_call_nonce = System::account_nonce(&safe_mapped);
        Executive::apply_extrinsic(ml_dsa_signed(
            safe_mapped,
            &safe_pq_seed,
            pq_evm_call(safe_addr, safe_addr, vec![], U256::zero()),
            self_call_nonce,
        ))
        .expect("Safe self-call valid")
        .expect("Safe self-call dispatches");
        let mut expected_one = [0u8; 32];
        expected_one[31] = 1;
        assert_eq!(
            pallet_evm::AccountStorages::<Runtime>::get(safe_addr, H256::zero()),
            H256::from(expected_one)
        );

        // 4. Non-recovered contract is STILL blocked by EIP-3607 (TransactionMustComeFromEOA).
        use pallet_evm::Runner;
        let err = <Runtime as pallet_evm::Config>::Runner::call(
            other_contract,
            vault_addr,
            vec![],
            U256::zero(),
            100_000,
            Some(<Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0),
            None,
            None,
            vec![],
            vec![],
            true,
            true,
            None,
            None,
            <Runtime as pallet_evm::Config>::config(),
        )
        .expect_err("non-recovered contract must fail EIP-3607");
        assert!(matches!(
            err.error,
            pallet_evm::Error::<Runtime>::TransactionMustComeFromEOA
        ));
    });
}

// Governance-recovered EvmAlias / HashedAccounts owners must be able to execute native and EVM
// transactions with their recovered PQ key while old HashedAccounts credentials stay rejected.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn governance_recover_restores_evm_alias_and_hashed_accounts_via_h160_and_native() {
    let sudo_pair = sr25519::Pair::from_seed(&[0x05; 32]);
    let sudo = AccountId::from(sudo_pair.public());
    let sudo_seed = [0x06; 32];
    let vault_addr = H160::repeat_byte(0x6c);
    let recipient = AccountId::new([0x6d; 32]);

    // Build two registered HashedV1 accounts (with EvmAliases) and one registered Hashed ML-DSA account.
    let v1_pair1 = sr25519::Pair::from_seed(&[0x41; 32]);
    let v1_desc1 = Descriptor {
        version: 1,
        scheme: Scheme::Sr25519,
        initial_commitment: key_commitment(Scheme::Sr25519, &v1_pair1.public().0),
    };
    let owner1 = AccountId::new(account_id(&v1_desc1));
    let alias1 = H160::from_slice(&AsRef::<[u8; 32]>::as_ref(&owner1)[..20]);

    let v1_pair2 = sr25519::Pair::from_seed(&[0x42; 32]);
    let v1_desc2 = Descriptor {
        version: 1,
        scheme: Scheme::Sr25519,
        initial_commitment: key_commitment(Scheme::Sr25519, &v1_pair2.public().0),
    };
    let owner2 = AccountId::new(account_id(&v1_desc2));
    let alias2 = H160::from_slice(&AsRef::<[u8; 32]>::as_ref(&owner2)[..20]);

    let (mldsa_seed3, mldsa_pub3, mldsa_desc3) = (0u32..256)
        .map(|attempt| {
            let mut seed = [0x43; 32];
            seed[..4].copy_from_slice(&attempt.to_le_bytes());
            let public = subtensor_hashed::mldsa::public_key_from_seed(&seed).unwrap();
            let descriptor = subtensor_hashed::mldsa::Descriptor {
                version: 2,
                algorithm: subtensor_hashed::mldsa::ALGORITHM,
                initial_commitment: subtensor_hashed::mldsa::commitment(&public),
            };
            (seed, public, descriptor)
        })
        .find(|(_, _, desc)| {
            subtensor_hashed::mldsa::rejects_legacy_public_keys(
                &subtensor_hashed::mldsa::account_id(desc),
            )
        })
        .expect("admissible hashed ML-DSA account");
    let owner3 = AccountId::new(subtensor_hashed::mldsa::account_id(&mldsa_desc3));
    let alias3 = H160::from_slice(&AsRef::<[u8; 32]>::as_ref(&owner3)[..20]);

    new_ext(sudo.clone()).execute_with(|| {
        bind_sudo_ml_dsa(&sudo, &sudo_seed);
        register_hashed(v1_desc1);
        register_hashed(v1_desc2);
        register_hashed(mldsa_desc3);

        assert_eq!(evm_origin::hashed_owner(&alias1), Some(owner1.clone()));
        assert_eq!(evm_origin::hashed_owner(&alias2), Some(owner2.clone()));
        assert_eq!(evm_origin::hashed_owner(&alias3), Some(owner3.clone()));

        let _ = Balances::make_free_balance_be(&owner1, BALANCE);
        let _ = Balances::make_free_balance_be(&owner2, BALANCE);
        let _ = Balances::make_free_balance_be(&owner3, BALANCE);
        let _ = Balances::make_free_balance_be(&recipient, TaoBalance::new(1_000_000_000));
        pallet_evm::AccountCodes::<Runtime>::insert(vault_addr, caller_recorder_bytecode());

        // Enable EcFrozen.
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::set_ec_frozen { frozen: true }),
        );

        // 1. Recover EvmAlias #1 via RecoveryTarget::H160(alias1).
        let pq_seed1 = [0x51; 32];
        let pq_pub1: frame_support::BoundedVec<u8, _> = ml_dsa_65_public_from_seed(&pq_seed1)
            .to_vec()
            .try_into()
            .unwrap();
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::governance_recover {
                target: RecoveryTarget::H160(alias1),
                scheme: PqScheme::MlDsa65,
                pq_public: pq_pub1,
            }),
        );
        // Must bind owner1 (the EvmAlias owner), NOT blake2("evm:" || alias1)!
        let legacy_mirror1 =
            pallet_evm::HashedAddressMapping::<sp_runtime::traits::BlakeTwo256>::into_account_id(
                alias1,
            );
        assert_ne!(legacy_mirror1, owner1);
        assert!(pallet_pq_keys::PqKeyOf::<Runtime>::contains_key(&owner1));
        assert!(pallet_pq_keys::PqKeyOfH160::<Runtime>::contains_key(alias1));
        assert!(!pallet_pq_keys::PqKeyOf::<Runtime>::contains_key(
            &legacy_mirror1
        ));

        // owner1 executes BOTH native balance transfer and PqKeys::evm_call(source = alias1) during freeze.
        let transfer = RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
            dest: Address::Id(recipient.clone()),
            value: TaoBalance::new(1_000_000_000),
        });
        let nonce1 = System::account_nonce(&owner1);
        Executive::apply_extrinsic(ml_dsa_signed(
            owner1.clone(),
            &pq_seed1,
            transfer.clone(),
            nonce1,
        ))
        .expect("recovered EvmAlias native tx valid")
        .expect("recovered EvmAlias native transfer dispatches");

        Executive::apply_extrinsic(ml_dsa_signed(
            owner1.clone(),
            &pq_seed1,
            pq_evm_call(alias1, vault_addr, vec![], U256::zero()),
            nonce1 + 1,
        ))
        .expect("recovered EvmAlias evm_call valid")
        .expect("recovered EvmAlias evm_call dispatches");
        let mut expected_alias1 = [0u8; 32];
        expected_alias1[12..].copy_from_slice(alias1.as_bytes());
        assert_eq!(
            pallet_evm::AccountStorages::<Runtime>::get(vault_addr, H256::zero()),
            H256::from(expected_alias1)
        );

        // SecurityFloor upgrade: recovered HashedV1 meets PqRequired and refuses weaker classical delegates.
        assert!(HashedAccounts::authority_meets(
            &owner1,
            pallet_hashed_accounts::SecurityFloor::PqRequired
        ));
        let weak_delegate = AccountId::new([0xfe; 32]);
        assert_noop!(
            Proxy::add_proxy(
                RuntimeOrigin::signed(owner1.clone()),
                Address::Id(weak_delegate),
                ProxyType::Any,
                0,
            ),
            pallet_subtensor_proxy::Error::<Runtime>::AccountPolicyViolation
        );

        // 2. Recover EvmAlias #2 via RecoveryTarget::Native(owner2).
        let pq_seed2 = [0x52; 32];
        let pq_pub2: frame_support::BoundedVec<u8, _> = ml_dsa_65_public_from_seed(&pq_seed2)
            .to_vec()
            .try_into()
            .unwrap();
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::governance_recover {
                target: RecoveryTarget::Native(owner2.clone()),
                scheme: PqScheme::MlDsa65,
                pq_public: pq_pub2,
            }),
        );
        assert!(pallet_pq_keys::PqKeyOf::<Runtime>::contains_key(&owner2));
        assert!(!pallet_pq_keys::PqKeyOfH160::<Runtime>::contains_key(
            alias2
        ));
        let nonce2 = System::account_nonce(&owner2);
        Executive::apply_extrinsic(ml_dsa_signed(
            owner2.clone(),
            &pq_seed2,
            transfer.clone(),
            nonce2,
        ))
        .expect("recovered Native HashedV1 tx valid")
        .expect("recovered Native HashedV1 transfer dispatches");

        // Native-recovered EvmAlias owner can still drive pallet_evm::call(source = alias2).
        let native_evm_call = RuntimeCall::EVM(pallet_evm::Call::call {
            source: alias2,
            target: vault_addr,
            input: vec![],
            value: U256::zero(),
            gas_limit: 200_000,
            max_fee_per_gas: <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price().0,
            max_priority_fee_per_gas: None,
            nonce: None,
            access_list: vec![],
            authorization_list: vec![],
        });
        Executive::apply_extrinsic(ml_dsa_signed(
            owner2.clone(),
            &pq_seed2,
            native_evm_call,
            nonce2 + 1,
        ))
        .expect("recovered Native HashedV1 pallet_evm::call valid")
        .expect("recovered Native HashedV1 pallet_evm::call dispatches");
        let mut expected_alias2 = [0u8; 32];
        expected_alias2[12..].copy_from_slice(alias2.as_bytes());
        assert_eq!(
            pallet_evm::AccountStorages::<Runtime>::get(vault_addr, H256::zero()),
            H256::from(expected_alias2)
        );

        // 3. Recover HashedAccounts ML-DSA account #3 via RecoveryTarget::H160(alias3) to SLH-DSA.
        let slh_seed3 = [0x53; 32];
        let slh_pub3: frame_support::BoundedVec<u8, _> =
            subtensor_pq_consensus::SlhDsaShake128s::public_from_seed(
                &derive_slh_dsa_shake_128s_seed(&slh_seed3),
            )
            .unwrap()
            .try_into()
            .unwrap();
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::governance_recover {
                target: RecoveryTarget::H160(alias3),
                scheme: PqScheme::SlhDsaShake128s,
                pq_public: slh_pub3,
            }),
        );
        // Old HashedAccounts ML-DSA credential must be rejected after PqKeys recovery.
        let nonce3 = System::account_nonce(&owner3);
        let old_ext3 = extension(nonce3);
        let old_payload3 = (&transfer, &old_ext3, old_ext3.implicit().unwrap()).encode();
        let old_header3 = subtensor_hashed::mldsa::Header {
            account: *owner3.as_ref(),
            version: 2,
            algorithm: mldsa_desc3.algorithm,
            generation: 0,
            public_key: mldsa_pub3,
            next_commitment: mldsa_desc3.initial_commitment,
        };
        let old_signed3 = old_header3
            .sign(&mldsa_seed3, &old_payload3, &[7; 32])
            .unwrap();
        let old_xt3 = UncheckedExtrinsic::new_signed(
            transfer.clone(),
            Address::Raw(old_signed3.encode()),
            Signature::Ed25519(sp_core::ed25519::Signature::from_raw(
                subtensor_hashed::mldsa::CARRIER_SIGNATURE,
            )),
            old_ext3,
        );
        assert!(Executive::apply_extrinsic(old_xt3).is_err());

        // New recovered SLH-DSA key executes native transfer and PqKeys::evm_call(source = alias3).
        Executive::apply_extrinsic(slh_signed(owner3.clone(), &slh_seed3, transfer, nonce3))
            .expect("recovered Hashed ML-DSA SLH native tx valid")
            .expect("recovered Hashed ML-DSA SLH native transfer dispatches");
        Executive::apply_extrinsic(slh_signed(
            owner3,
            &slh_seed3,
            pq_evm_call(alias3, vault_addr, vec![], U256::zero()),
            nonce3 + 1,
        ))
        .expect("recovered Hashed ML-DSA SLH evm_call valid")
        .expect("recovered Hashed ML-DSA SLH evm_call dispatches");

        // 4. Even after unfreezing, owner1's old HashedV1 credential remains permanently rejected.
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::set_ec_frozen { frozen: false }),
        );
        let v1_addr1 = SignerAddress {
            version: 1,
            account: *owner1.as_ref(),
            scheme: Scheme::Sr25519,
            generation: 0,
            public_key: v1_pair1.public().0,
            next_commitment: key_commitment(
                Scheme::Sr25519,
                &sr25519::Pair::from_seed(&[0x49; 32]).public().0,
            ),
        };
        let v1_ext1 = extension(System::account_nonce(&owner1));
        let v1_call1 = RuntimeCall::System(frame_system::Call::remark { remark: vec![1] });
        let v1_msg1 =
            node_subtensor_runtime::hashed_extrinsic::signing_hash(&v1_addr1, &v1_call1, &v1_ext1)
                .unwrap();
        let v1_xt1 = UncheckedExtrinsic::new_signed(
            v1_call1,
            Address::Raw(v1_addr1.encode()),
            Signature::Sr25519(v1_pair1.sign(&v1_msg1)),
            v1_ext1,
        );
        assert!(Executive::apply_extrinsic(v1_xt1).is_err());
    });
}

#[test]
fn governance_recover_clears_eoa_eip7702_delegation_and_blocks_ecdsa() {
    let sudo_pair = sr25519::Pair::from_seed(&[0x07; 32]);
    let sudo = AccountId::from(sudo_pair.public());
    let sudo_seed = [0x08; 32];
    let eoa_pair = ecdsa::Pair::from_seed(&[0x61; 32]);
    let eoa = ecdsa_h160(&eoa_pair);
    let vault_addr = H160::repeat_byte(0x6e);

    new_ext(sudo.clone()).execute_with(|| {
        bind_sudo_ml_dsa(&sudo, &sudo_seed);
        let mapped = evm_origin::HashedAddressMapping::into_account_id(eoa);
        let _ = Balances::make_free_balance_be(&mapped, BALANCE);
        pallet_evm::AccountCodes::<Runtime>::insert(vault_addr, caller_recorder_bytecode());

        // Install a 23-byte EIP-7702 delegation on the lost-seed EOA.
        let mut delegation = vec![0xef, 0x01, 0x00];
        delegation.extend_from_slice(&[0xbb; 20]);
        pallet_evm::AccountCodes::<Runtime>::insert(eoa, delegation);

        let pq_seed = [0x62; 32];
        let pq_pub: frame_support::BoundedVec<u8, _> = ml_dsa_65_public_from_seed(&pq_seed)
            .to_vec()
            .try_into()
            .unwrap();
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::governance_recover {
                target: RecoveryTarget::H160(eoa),
                scheme: PqScheme::MlDsa65,
                pq_public: pq_pub,
            }),
        );
        assert!(!pallet_evm::AccountCodes::<Runtime>::contains_key(eoa));

        // Legacy Ethereum ECDSA transaction is rejected with Custom(220).
        let eth_call = ethereum_legacy_tx(&eoa_pair, 0);
        let info = eth_call.check_self_contained().expect("self-contained");
        assert_eq!(info, Err(InvalidTransaction::Custom(220).into()));
        let xt = UncheckedExtrinsic::new_bare(eth_call);
        assert_eq!(
            Executive::validate_transaction(TransactionSource::External, xt, H256::zero()),
            Err(InvalidTransaction::Custom(220).into())
        );

        // Recovered PQ key drives PqKeys::evm_call cleanly even during EC freeze.
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::set_ec_frozen { frozen: true }),
        );
        Executive::apply_extrinsic(ml_dsa_signed(
            mapped,
            &pq_seed,
            pq_evm_call(eoa, vault_addr, vec![], U256::zero()),
            0,
        ))
        .expect("recovered EOA evm_call valid")
        .expect("recovered EOA evm_call dispatches");
    });
}

// PROTECTED_REGRESSION: governance recovery revokes classical derivative and multisig spending
// authority before EcFrozen while preserving depositor deposit cancellation; changes require
// explicit human approval.
#[test]
fn governance_recover_revokes_derivative_and_multisig_spending_before_freeze() {
    use frame_support::{assert_noop, assert_ok};
    use node_subtensor_runtime::{Multisig, Utility};
    use sp_runtime::DispatchError;

    let sudo_pair = sr25519::Pair::from_seed(&[0x71; 32]);
    let sudo = AccountId::from(sudo_pair.public());
    let sudo_seed = [0x72; 32];
    let parent = AccountId::new([0x73; 32]);
    let sig1 = AccountId::new([0x74; 32]);
    let sig2 = AccountId::new([0x75; 32]);
    let recipient = AccountId::new([0x76; 32]);

    new_ext(sudo.clone()).execute_with(|| {
        bind_sudo_ml_dsa(&sudo, &sudo_seed);
        assert!(!pallet_pq_keys::EcFrozen::<Runtime>::get());
        let _ = Balances::make_free_balance_be(&parent, BALANCE);
        let _ = Balances::make_free_balance_be(&sig1, BALANCE);
        let _ = Balances::make_free_balance_be(&sig2, BALANCE);
        let _ = Balances::make_free_balance_be(&recipient, TaoBalance::new(1_000_000_000));

        // 1. Standard derivative + safe derivative accounts.
        let derived = Utility::derivative_account_id(parent.clone(), 0).unwrap();
        let safe_derived = Utility::safe_derivative_account_id(parent.clone(), 0).unwrap();
        let _ = Balances::make_free_balance_be(&derived, BALANCE);
        let _ = Balances::make_free_balance_be(&safe_derived, BALANCE);

        // Before recovery, parent can spend from derived accounts.
        let spend = |amt| {
            Box::new(RuntimeCall::Balances(
                pallet_balances::Call::transfer_keep_alive {
                    dest: recipient.clone().into(),
                    value: TaoBalance::new(amt),
                },
            ))
        };
        assert_ok!(Utility::as_derivative(
            RuntimeOrigin::signed(parent.clone()),
            0,
            spend(10_000)
        ));
        assert_ok!(Utility::as_safe_derivative(
            RuntimeOrigin::signed(parent.clone()),
            0,
            spend(10_000)
        ));

        // Recover both derivative accounts via Root governance_recover.
        let deriv_pq_seed = [0x77; 32];
        let deriv_pq_pub: frame_support::BoundedVec<u8, _> =
            ml_dsa_65_public_from_seed(&deriv_pq_seed)
                .to_vec()
                .try_into()
                .unwrap();
        for target in [derived.clone(), safe_derived.clone()] {
            sudo_call(
                &sudo,
                &sudo_seed,
                RuntimeCall::PqKeys(pallet_pq_keys::Call::governance_recover {
                    target: RecoveryTarget::Native(target),
                    scheme: PqScheme::MlDsa65,
                    pq_public: deriv_pq_pub.clone(),
                }),
            );
        }

        // Original parent can NO LONGER spend from either recovered derivative even before EcFrozen.
        assert_noop!(
            Utility::as_derivative(RuntimeOrigin::signed(parent.clone()), 0, spend(10_000)),
            DispatchError::Other("DerivedAccountBound")
        );
        assert_noop!(
            Utility::as_safe_derivative(RuntimeOrigin::signed(parent), 0, spend(10_000)),
            DispatchError::Other("DerivedAccountBound")
        );

        // Recovered PQ key CAN spend from the derivative account directly.
        let before = Balances::free_balance(&recipient);
        Executive::apply_extrinsic(ml_dsa_signed(
            derived,
            &deriv_pq_seed,
            RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                dest: recipient.clone().into(),
                value: TaoBalance::new(50_000),
            }),
            0,
        ))
        .expect("recovered derivative PQ tx valid")
        .expect("recovered derivative PQ tx dispatches");
        assert_eq!(
            Balances::free_balance(&recipient),
            before + TaoBalance::new(50_000)
        );

        // 2. Multisig (threshold 1 and threshold 2 with an already-open approval).
        let mut signatories = vec![sig1.clone(), sig2.clone()];
        signatories.sort();
        let ms1 = Multisig::multi_account_id(&signatories, 1);
        let ms2 = Multisig::multi_account_id(&signatories, 2);
        let _ = Balances::make_free_balance_be(&ms1, BALANCE);
        let _ = Balances::make_free_balance_be(&ms2, BALANCE);

        // Open a 1-of-2 pending approval BEFORE governance recovery.
        let ms_call = spend(20_000);
        let ms_call_hash = sp_io::hashing::blake2_256(&ms_call.encode());
        assert_ok!(Multisig::approve_as_multi(
            RuntimeOrigin::signed(sig1.clone()),
            2,
            vec![sig2.clone()],
            None,
            ms_call_hash,
            frame_support::weights::Weight::MAX,
        ));
        let timepoint = Multisig::timepoint();

        // Recover both multisig accounts via governance_recover.
        let ms_pq_seed = [0x78; 32];
        let ms_pq_pub: frame_support::BoundedVec<u8, _> = ml_dsa_65_public_from_seed(&ms_pq_seed)
            .to_vec()
            .try_into()
            .unwrap();
        for target in [ms1.clone(), ms2.clone()] {
            sudo_call(
                &sudo,
                &sudo_seed,
                RuntimeCall::PqKeys(pallet_pq_keys::Call::governance_recover {
                    target: RecoveryTarget::Native(target),
                    scheme: PqScheme::MlDsa65,
                    pq_public: ms_pq_pub.clone(),
                }),
            );
        }

        // Neither threshold-1 nor the pending 2-of-2 quorum can execute after recovery!
        assert_noop!(
            Multisig::as_multi_threshold_1(
                RuntimeOrigin::signed(sig1.clone()),
                vec![sig2.clone()],
                spend(20_000),
            ),
            DispatchError::Other("MultisigAccountBound")
        );
        assert_noop!(
            Multisig::as_multi(
                RuntimeOrigin::signed(sig2.clone()),
                2,
                vec![sig1.clone()],
                Some(timepoint),
                ms_call,
                frame_support::weights::Weight::MAX,
            ),
            DispatchError::Other("MultisigAccountBound")
        );
        // Original depositor can still cancel the pre-existing pending multisig to reclaim deposit.
        assert_ok!(Multisig::cancel_as_multi(
            RuntimeOrigin::signed(sig1),
            2,
            vec![sig2],
            timepoint,
            ms_call_hash,
        ));

        // Recovered PQ key CAN spend from ms2 directly.
        let before_ms = Balances::free_balance(&recipient);
        Executive::apply_extrinsic(ml_dsa_signed(
            ms2,
            &ms_pq_seed,
            RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
                dest: recipient.clone().into(),
                value: TaoBalance::new(30_000),
            }),
            0,
        ))
        .expect("recovered multisig PQ tx valid")
        .expect("recovered multisig PQ tx dispatches");
        assert_eq!(
            Balances::free_balance(&recipient),
            before_ms + TaoBalance::new(30_000)
        );
    });
}

// PROTECTED_REGRESSION: live limit-order approvals are revoked on governance recovery and PQ
// key binding so a relayer cannot execute pre-existing orders after authority changes; changes
// require explicit human approval.
#[test]
fn governance_recover_revokes_live_limit_order_approvals() {
    use frame_support::BoundedBTreeMap;
    use pallet_limit_orders::{AccountOrderApprovals, ApprovedOrders, OrderApproval, OrderStatus};

    let sudo_pair = sr25519::Pair::from_seed(&[0x81; 32]);
    let sudo = AccountId::from(sudo_pair.public());
    let sudo_seed = [0x82; 32];
    let trader = AccountId::new([0x83; 32]);

    new_ext(sudo.clone()).execute_with(|| {
        bind_sudo_ml_dsa(&sudo, &sudo_seed);
        let _ = Balances::make_free_balance_be(&trader, BALANCE);

        // Seed two approvals: one live (status = None) and one already Fulfilled.
        let mut orders = BoundedBTreeMap::new();
        orders
            .try_insert(
                1u64,
                OrderApproval {
                    id: H256::repeat_byte(0x11),
                    commitment: [0x22; 64],
                    expiry: u64::MAX,
                    status: None,
                },
            )
            .unwrap();
        orders
            .try_insert(
                2u64,
                OrderApproval {
                    id: H256::repeat_byte(0x33),
                    commitment: [0x44; 64],
                    expiry: u64::MAX,
                    status: Some(OrderStatus::Fulfilled),
                },
            )
            .unwrap();
        ApprovedOrders::<Runtime>::insert(
            &trader,
            AccountOrderApprovals {
                highest_nonce: Some(2),
                orders,
            },
        );

        let pq_seed = [0x84; 32];
        let pq_pub: frame_support::BoundedVec<u8, _> = ml_dsa_65_public_from_seed(&pq_seed)
            .to_vec()
            .try_into()
            .unwrap();
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::governance_recover {
                target: RecoveryTarget::Native(trader.clone()),
                scheme: PqScheme::MlDsa65,
                pq_public: pq_pub,
            }),
        );

        let after = ApprovedOrders::<Runtime>::get(&trader).expect("watermark retained");
        assert_eq!(after.highest_nonce, Some(2));
        assert_eq!(
            after.orders.get(&1).and_then(|a| a.status.clone()),
            Some(OrderStatus::Cancelled),
            "live order approval must be cancelled on governance recovery"
        );
        assert_eq!(
            after.orders.get(&2).and_then(|a| a.status.clone()),
            Some(OrderStatus::Fulfilled),
            "already fulfilled order status must stay unchanged"
        );
    });
}

// PROTECTED_REGRESSION: after H160 governance recovery of a registered EvmAliases owner,
// the owner retains EVM::withdraw permission to sweep delayed TAO payouts from the legacy
// backing account while EVM::call remains blocked; changes require explicit human approval.
#[test]
fn h160_recovery_allows_registered_evm_alias_owner_to_withdraw_delayed_payout() {
    use frame_support::assert_noop;
    use pallet_evm::AddressMapping;

    let sudo_pair = sr25519::Pair::from_seed(&[0x91; 32]);
    let sudo = AccountId::from(sudo_pair.public());
    let sudo_seed = [0x92; 32];
    let bystander = AccountId::new([0x93; 32]);

    let v1_pair = sr25519::Pair::from_seed(&[0x94; 32]);
    let v1_desc = Descriptor {
        version: 1,
        scheme: Scheme::Sr25519,
        initial_commitment: key_commitment(Scheme::Sr25519, &v1_pair.public().0),
    };
    let owner = AccountId::new(account_id(&v1_desc));
    let alias = H160::from_slice(&AsRef::<[u8; 32]>::as_ref(&owner)[..20]);

    new_ext(sudo.clone()).execute_with(|| {
        bind_sudo_ml_dsa(&sudo, &sudo_seed);
        register_hashed(v1_desc);
        assert_eq!(evm_origin::hashed_owner(&alias), Some(owner.clone()));

        let _ = Balances::make_free_balance_be(&owner, BALANCE);
        let _ = Balances::make_free_balance_be(&bystander, BALANCE);

        // Recover via RecoveryTarget::H160(alias) and enable EcFrozen.
        let pq_seed = [0x95; 32];
        let pq_pub: frame_support::BoundedVec<u8, _> = ml_dsa_65_public_from_seed(&pq_seed)
            .to_vec()
            .try_into()
            .unwrap();
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::governance_recover {
                target: RecoveryTarget::H160(alias),
                scheme: PqScheme::MlDsa65,
                pq_public: pq_pub,
            }),
        );
        sudo_call(
            &sudo,
            &sudo_seed,
            RuntimeCall::PqKeys(pallet_pq_keys::Call::set_ec_frozen { frozen: true }),
        );

        // Simulate a delayed TAO payout landing in the legacy backing account for `alias`.
        let legacy_backing = evm_origin::HashedAddressMapping::withdraw_source_account_id(alias);
        assert_ne!(legacy_backing, owner);
        let payout = TaoBalance::new(7_000_000_000);
        let _ = Balances::make_free_balance_be(&legacy_backing, payout);

        // Bystander cannot withdraw.
        assert_noop!(
            node_subtensor_runtime::EVM::withdraw(RuntimeOrigin::signed(bystander), alias, payout,),
            sp_runtime::DispatchError::BadOrigin
        );

        // Direct EVM::call remains rejected once PqKeyOfH160 is installed.
        assert_noop!(
            node_subtensor_runtime::EVM::call(
                RuntimeOrigin::signed(owner.clone()),
                alias,
                H160::repeat_byte(0xaa),
                vec![],
                U256::zero(),
                100_000,
                U256::from(10_000_000_000u128),
                None,
                None,
                vec![],
                vec![],
            ),
            sp_runtime::DispatchError::BadOrigin
        );

        // Recovered owner signing with its PQ key CAN withdraw the delayed payout!
        let owner_before = Balances::free_balance(&owner);
        let owner_nonce = System::account_nonce(&owner);
        Executive::apply_extrinsic(ml_dsa_signed(
            owner.clone(),
            &pq_seed,
            RuntimeCall::EVM(pallet_evm::Call::withdraw {
                address: alias,
                value: payout,
            }),
            owner_nonce,
        ))
        .expect("recovered alias owner withdraw tx valid")
        .expect("recovered alias owner withdraw tx dispatches");

        assert_eq!(Balances::free_balance(&legacy_backing), TaoBalance::new(0));
        assert!(
            Balances::free_balance(&owner) > owner_before,
            "owner balance must increase after withdrawing delayed payout"
        );
    });
}

// PROTECTED_REGRESSION: the generic EVM Dispatch precompile runs inside the EVM execution
// context and cannot install a native-only PqKeys binding that would lock out both EVM signing
// routes; changes require explicit human approval.
#[test]
fn evm_dispatch_precompile_cannot_create_native_only_pq_binding() {
    use pallet_evm::{AddressMapping, Runner};
    use pallet_pq_keys::{KeyAlg, KeyCommitment};

    let sudo_pair = sr25519::Pair::from_seed(&[0xa1; 32]);
    let sudo = AccountId::from(sudo_pair.public());
    let caller = H160::repeat_byte(0xa2);
    let dispatch_precompile = H160::from_low_u64_be(6);

    new_ext(sudo).execute_with(|| {
        let mapped = evm_origin::HashedAddressMapping::into_account_id(caller);
        let _ = Balances::make_free_balance_be(&mapped, BALANCE);

        let bind_call = RuntimeCall::PqKeys(pallet_pq_keys::Call::bind_with_commitment {
            commitment: KeyCommitment {
                alg: KeyAlg::MlDsa65,
                hash: H256::repeat_byte(0xa3),
            },
        });
        let result = <Runtime as pallet_evm::Config>::Runner::call(
            caller,
            dispatch_precompile,
            bind_call.encode(),
            U256::zero(),
            5_000_000,
            None,
            None,
            None,
            vec![],
            vec![],
            false,
            false,
            None,
            None,
            <Runtime as pallet_evm::Config>::config(),
        )
        .expect("runner executes");

        assert!(
            !result.exit_reason.is_succeed(),
            "Dispatch precompile must reject PqKeys::bind_with_commitment: {:?}",
            result.exit_reason
        );
        assert!(!pallet_pq_keys::PqCommitmentOf::<Runtime>::contains_key(
            &mapped
        ));
        assert!(!pallet_pq_keys::PqKeyOf::<Runtime>::contains_key(&mapped));
        assert!(
            evm_origin::ensure_legacy_ethereum_allowed(&caller).is_ok(),
            "classical Ethereum signing must remain enabled after rejected Dispatch precompile call"
        );
    });
}

#[test]
fn immediate_aura_swap_refreshes_and_clears_stale_mev_shield_keys() {
    use frame_support::{assert_ok, traits::OnInitialize};
    use node_subtensor_runtime::{AdminUtils, Aura};
    use sp_consensus_aura::AURA_ENGINE_ID;
    use sp_runtime::{Digest, DigestItem};
    use subtensor_pq_consensus::PqAuthorityId;

    let sudo_pair = sr25519::Pair::from_seed(&[0xb1; 32]);
    let sudo = AccountId::from(sudo_pair.public());

    new_ext(sudo).execute_with(|| {
        let old_a = PqAuthorityId::Legacy([1; 32]);
        let old_b = PqAuthorityId::Legacy([2; 32]);
        let old_c = PqAuthorityId::Legacy([3; 32]);
        let new_a = PqAuthorityId::Legacy([4; 32]);
        let new_b = PqAuthorityId::Legacy([5; 32]);
        let new_c = PqAuthorityId::Legacy([6; 32]);

        let key_old_b: frame_support::BoundedVec<u8, _> = vec![0x12u8; 1184].try_into().unwrap();
        let key_old_c: frame_support::BoundedVec<u8, _> = vec![0x13u8; 1184].try_into().unwrap();
        let key_new_b: frame_support::BoundedVec<u8, _> = vec![0x25u8; 1184].try_into().unwrap();

        Aura::change_authorities(
            vec![old_a.clone(), old_b.clone(), old_c.clone()]
                .try_into()
                .unwrap(),
        );
        pallet_shield::AuthorKeys::<Runtime>::insert(&old_b, &key_old_b);
        pallet_shield::AuthorKeys::<Runtime>::insert(&old_c, &key_old_c);
        // Only new_b has announced a key; new_c has NOT announced yet.
        pallet_shield::AuthorKeys::<Runtime>::insert(&new_b, &key_new_b);

        // Initialize block 3 at slot 3: current = idx 0 (old_a), N+1 = idx 1 (old_b), N+2 = idx 2 (old_c).
        System::initialize(
            &3,
            &Default::default(),
            &Digest {
                logs: vec![DigestItem::PreRuntime(AURA_ENGINE_ID, 3u64.encode())],
            },
        );
        Aura::on_initialize(3);
        pallet_shield::PendingKey::<Runtime>::put(&key_old_b);
        pallet_shield::NextKey::<Runtime>::put(&key_old_c);

        // Immediate Aura rotation to [new_a, new_b, new_c] must refresh PendingKey to new_b
        // and clear stale NextKey (since new_c has no announced ML-KEM key).
        assert_ok!(AdminUtils::swap_authorities(
            RuntimeOrigin::root(),
            vec![new_a, new_b, new_c].try_into().unwrap(),
        ));
        assert_eq!(pallet_shield::PendingKey::<Runtime>::get(), Some(key_new_b));
        assert_eq!(pallet_shield::NextKey::<Runtime>::get(), None);
        assert_eq!(pallet_shield::NextKeyExpiresAt::<Runtime>::get(), None);
    });
}

// A third party associating an unowned address as its hotkey must not block the target
// account from binding a PQ key before EcFrozen.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn hostile_hotkey_association_cannot_block_pre_freeze_pq_binding() {
    use frame_support::assert_ok;

    let sudo_pair = sr25519::Pair::from_seed(&[0xc1; 32]);
    let sudo = AccountId::from(sudo_pair.public());
    let attacker = AccountId::new([0xc2; 32]);
    let victim = AccountId::new([0xc3; 32]);

    new_ext(sudo).execute_with(|| {
        let _ = Balances::make_free_balance_be(&attacker, TaoBalance::new(10_000_000_000));
        let _ = Balances::make_free_balance_be(&victim, TaoBalance::new(10_000_000_000));
        // Classical attacker associates victim as its hotkey without victim's consent.
        assert_ok!(pallet_subtensor::Pallet::<Runtime>::try_associate_hotkey(
            RuntimeOrigin::signed(attacker.clone()),
            victim.clone(),
        ));
        assert_eq!(pallet_subtensor::Owner::<Runtime>::get(&victim), attacker);
        // Victim can still bind its own ML-DSA-65 commitment pre-freeze!
        let pq_pub = ml_dsa_65_public_from_seed(&[0xc4; 32]);
        let commitment = pallet_pq_keys::key_commitment(pallet_pq_keys::KeyAlg::MlDsa65, &pq_pub);
        assert_ok!(PqKeys::bind_with_commitment(
            RuntimeOrigin::signed(victim.clone()),
            commitment,
        ));
        assert!(PqKeys::is_non_ecc_pq_bound(&victim));
    });
}

// Nested hashed ML-DSA multisig Sudo approved by freeze readiness must be able to execute
// its complete inner+outer approval sequence and reverse EcFrozen while HashedAccounts is paused.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn nested_hashed_mldsa_multisig_sudo_can_reverse_freeze_while_paused() {
    use frame_support::assert_ok;
    use node_subtensor_runtime::Multisig;

    let make_mldsa = |tag: u8| {
        (0u32..256)
            .map(|attempt| {
                let mut seed = [tag; 32];
                seed[..4].copy_from_slice(&attempt.to_le_bytes());
                let public = subtensor_hashed::mldsa::public_key_from_seed(&seed).unwrap();
                let desc = subtensor_hashed::mldsa::Descriptor {
                    version: 2,
                    algorithm: subtensor_hashed::mldsa::ALGORITHM,
                    initial_commitment: subtensor_hashed::mldsa::commitment(&public),
                };
                (seed, public, desc)
            })
            .find(|(_, _, desc)| {
                subtensor_hashed::mldsa::rejects_legacy_public_keys(
                    &subtensor_hashed::mldsa::account_id(desc),
                )
            })
            .expect("admissible hashed ML-DSA account")
    };

    let (seed_a, pub_a, desc_a) = make_mldsa(0xd1);
    let (seed_b, pub_b, desc_b) = make_mldsa(0xd2);
    let (seed_c, pub_c, desc_c) = make_mldsa(0xd3);
    let acct_a = AccountId::new(subtensor_hashed::mldsa::account_id(&desc_a));
    let acct_b = AccountId::new(subtensor_hashed::mldsa::account_id(&desc_b));
    let acct_c = AccountId::new(subtensor_hashed::mldsa::account_id(&desc_c));

    let mut inner_members = vec![acct_a.clone(), acct_b.clone()];
    inner_members.sort();
    let inner_ms = Multisig::multi_account_id(&inner_members, 2);

    let mut outer_members = vec![inner_ms.clone(), acct_c.clone()];
    outer_members.sort();
    let outer_ms = Multisig::multi_account_id(&outer_members, 2);

    let sign_hashed_mldsa = |account: &AccountId,
                             seed: &[u8; 32],
                             public_key: [u8; 1952],
                             desc: &subtensor_hashed::mldsa::Descriptor,
                             call: RuntimeCall,
                             nonce: u32| {
        let ext = extension(nonce);
        let payload = (&call, &ext, ext.implicit().expect("implicit")).encode();
        let mut next_seed = *seed;
        next_seed[31] ^= 0xff;
        let next_pub = subtensor_hashed::mldsa::public_key_from_seed(&next_seed).unwrap();
        let header = subtensor_hashed::mldsa::Header {
            account: *account.as_ref(),
            version: subtensor_hashed::mldsa::VERSION,
            algorithm: desc.algorithm,
            generation: 0,
            public_key,
            next_commitment: subtensor_hashed::mldsa::commitment(&next_pub),
        };
        let signed = header.sign(seed, &payload, &[7; 32]).unwrap();
        UncheckedExtrinsic::new_signed(
            call,
            Address::Raw(signed.encode()),
            Signature::Ed25519(sp_core::ed25519::Signature::from_raw(
                subtensor_hashed::mldsa::CARRIER_SIGNATURE,
            )),
            ext,
        )
    };

    new_ext(outer_ms.clone()).execute_with(|| {
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
        for acct in [&acct_a, &acct_b, &acct_c, &inner_ms, &outer_ms] {
            let _ = Balances::make_free_balance_be(acct, TaoBalance::new(100_000_000_000));
        }
        register_hashed(desc_a);
        register_hashed(desc_b);
        register_hashed(desc_c);
        assert_ok!(HashedAccounts::register_derived(
            RuntimeOrigin::signed(inner_ms.clone()),
            pallet_hashed_accounts::DerivedDescriptor::Multisig {
                threshold: 2,
                signatories: inner_members.clone().try_into().unwrap(),
            },
        ));
        assert_ok!(HashedAccounts::register_derived(
            RuntimeOrigin::signed(outer_ms.clone()),
            pallet_hashed_accounts::DerivedDescriptor::Multisig {
                threshold: 2,
                signatories: outer_members.clone().try_into().unwrap(),
            },
        ));

        // Pause HashedAccounts and freeze EC — readiness check approves nested multisig Sudo!
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(false);
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        assert!(pallet_pq_keys::EcFrozen::<Runtime>::get());

        // Construct the unfreeze call: outer_ms -> Sudo::sudo(PqKeys::set_ec_frozen(false)).
        let unfreeze = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
            call: Box::new(RuntimeCall::PqKeys(pallet_pq_keys::Call::set_ec_frozen {
                frozen: false,
            })),
        });
        use frame_support::dispatch::GetDispatchInfo;
        let open_outer_from_inner = RuntimeCall::Multisig(pallet_multisig::Call::as_multi {
            threshold: 2,
            other_signatories: vec![acct_c.clone()],
            maybe_timepoint: None,
            call: Box::new(unfreeze.clone()),
            max_weight: unfreeze.get_dispatch_info().call_weight,
        });

        // Step 1: Leaf A opens inner_ms approval for opening outer_ms (must NOT be rejected!).
        let call_a = RuntimeCall::Multisig(pallet_multisig::Call::as_multi {
            threshold: 2,
            other_signatories: vec![acct_b.clone()],
            maybe_timepoint: None,
            call: Box::new(open_outer_from_inner.clone()),
            max_weight: open_outer_from_inner.get_dispatch_info().call_weight,
        });
        let xt_a = sign_hashed_mldsa(
            &acct_a,
            &seed_a,
            pub_a,
            &desc_a,
            call_a,
            System::account_nonce(&acct_a),
        );
        Executive::validate_transaction(
            TransactionSource::External,
            xt_a.clone(),
            System::parent_hash(),
        )
        .expect("leaf A opening inner multisig validates while paused");
        Executive::apply_extrinsic(xt_a)
            .expect("leaf A applies")
            .expect("leaf A dispatches");

        let inner_tp = pallet_multisig::Multisigs::<Runtime>::iter_prefix(&inner_ms)
            .next()
            .expect("inner multisig pending")
            .1
            .when;
        // Step 2: Leaf B completes inner_ms -> opens outer_ms!
        let call_b = RuntimeCall::Multisig(pallet_multisig::Call::as_multi {
            threshold: 2,
            other_signatories: vec![acct_a.clone()],
            maybe_timepoint: Some(inner_tp),
            call: Box::new(open_outer_from_inner.clone()),
            max_weight: open_outer_from_inner.get_dispatch_info().call_weight,
        });
        let xt_b = sign_hashed_mldsa(
            &acct_b,
            &seed_b,
            pub_b,
            &desc_b,
            call_b,
            System::account_nonce(&acct_b),
        );
        Executive::apply_extrinsic(xt_b)
            .expect("leaf B applies")
            .expect("leaf B dispatches");

        let outer_tp = pallet_multisig::Multisigs::<Runtime>::iter_prefix(&outer_ms)
            .next()
            .expect("outer multisig pending")
            .1
            .when;
        // Step 3: Leaf C completes outer_ms -> executes Sudo::sudo(set_ec_frozen(false))!
        let call_c = RuntimeCall::Multisig(pallet_multisig::Call::as_multi {
            threshold: 2,
            other_signatories: vec![inner_ms.clone()],
            maybe_timepoint: Some(outer_tp),
            call: Box::new(unfreeze.clone()),
            max_weight: unfreeze.get_dispatch_info().call_weight,
        });
        let xt_c = sign_hashed_mldsa(
            &acct_c,
            &seed_c,
            pub_c,
            &desc_c,
            call_c,
            System::account_nonce(&acct_c),
        );
        Executive::apply_extrinsic(xt_c)
            .expect("leaf C applies")
            .expect("leaf C dispatches");

        assert!(
            !pallet_pq_keys::EcFrozen::<Runtime>::get(),
            "nested hashed ML-DSA multisig Sudo must reverse EcFrozen while paused"
        );
        assert_eq!(pallet_sudo::Key::<Runtime>::get(), Some(outer_ms));
    });
}

#[test]
fn former_sudo_parent_and_signatory_lose_sudo_exemptions_after_recovery() {
    use frame_support::assert_ok;
    use node_subtensor_runtime::{Multisig, Utility};

    let parent_pair = sr25519::Pair::from_seed(&[0xe1; 32]);
    let parent = AccountId::from(parent_pair.public());
    let sig_a_pair = sr25519::Pair::from_seed(&[0xe2; 32]);
    let sig_a = AccountId::from(sig_a_pair.public());
    let sig_b_pair = sr25519::Pair::from_seed(&[0xe3; 32]);
    let sig_b = AccountId::from(sig_b_pair.public());

    let derived_sudo = Utility::derivative_account_id(parent.clone(), 0).unwrap();
    let mut members = vec![sig_a.clone(), sig_b.clone()];
    members.sort();
    let ms_sudo = Multisig::multi_account_id(&members, 2);

    let sudo_remark = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
        call: Box::new(RuntimeCall::System(frame_system::Call::remark {
            remark: vec![],
        })),
    });

    // 1. Derivative Sudo: zero-balance parent loses Sudo fee/provider exemption after recovery.
    new_ext(derived_sudo.clone()).execute_with(|| {
        let deriv_call = RuntimeCall::Utility(pallet_subtensor_utility::Call::as_derivative {
            index: 0,
            call: Box::new(sudo_remark.clone()),
        });
        let xt = sr25519_signed(&parent_pair, deriv_call, 0);
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                xt.clone(),
                System::parent_hash(),
            )
            .is_ok(),
            "active derivative Sudo parent gets Sudo fee/provider waiver"
        );
        let recovered_pub = ml_dsa_65_public_from_seed(&[0xe4; 32])
            .to_vec()
            .try_into()
            .unwrap();
        assert_ok!(PqKeys::governance_recover(
            RuntimeOrigin::root(),
            RecoveryTarget::Native(derived_sudo.clone()),
            PqScheme::MlDsa65,
            recovered_pub,
        ));
        assert!(
            Executive::validate_transaction(TransactionSource::External, xt, System::parent_hash())
                .is_err(),
            "former derivative Sudo parent must lose Sudo exemptions after recovery"
        );
    });

    // 2. Multisig Sudo: zero-balance completing signatory loses Sudo fee exemption after recovery.
    new_ext(ms_sudo.clone()).execute_with(|| {
        let _ = Balances::make_free_balance_be(&sig_b, TaoBalance::new(100_000_000_000));
        assert_ok!(Multisig::as_multi(
            RuntimeOrigin::signed(sig_b.clone()),
            2,
            vec![sig_a.clone()],
            None,
            Box::new(sudo_remark.clone()),
            frame_support::weights::Weight::zero(),
        ));
        let tp = Multisig::timepoint();
        let ms_call = RuntimeCall::Multisig(pallet_multisig::Call::as_multi {
            threshold: 2,
            other_signatories: vec![sig_b.clone()],
            maybe_timepoint: Some(tp),
            call: Box::new(sudo_remark),
            max_weight: frame_support::weights::Weight::from_parts(5_000_000_000, 200_000),
        });
        let xt = sr25519_signed(&sig_a_pair, ms_call, 0);
        assert!(
            Executive::validate_transaction(
                TransactionSource::External,
                xt.clone(),
                System::parent_hash(),
            )
            .is_ok(),
            "active completing multisig Sudo signatory gets Sudo fee waiver"
        );
        let recovered_pub = ml_dsa_65_public_from_seed(&[0xe5; 32])
            .to_vec()
            .try_into()
            .unwrap();
        assert_ok!(PqKeys::governance_recover(
            RuntimeOrigin::root(),
            RecoveryTarget::Native(ms_sudo.clone()),
            PqScheme::MlDsa65,
            recovered_pub,
        ));
        assert!(
            Executive::validate_transaction(TransactionSource::External, xt, System::parent_hash())
                .is_err(),
            "former multisig Sudo signatory must lose Sudo exemptions after recovery"
        );
    });
}

#[test]
fn composite_accounts_retain_truncated_evm_route_during_freeze() {
    use frame_support::assert_ok;
    use node_subtensor_runtime::evm_origin::{
        EnsureAddressTruncatedNonZero, EnsureWithdrawAddressTruncatedNonZero,
    };
    use pallet_evm::EnsureAddressOrigin;

    let sudo = AccountId::new([0xf1; 32]);
    let outer_pq = AccountId::new([0xf2; 32]);
    let composite = AccountId::new([0xf3; 32]);
    let composite_h160 = H160::from_slice(&AsRef::<[u8; 32]>::as_ref(&composite)[..20]);
    let migrated_v1 = AccountId::new([0xf4; 32]);
    let migrated_h160 = H160::from_slice(&AsRef::<[u8; 32]>::as_ref(&migrated_v1)[..20]);

    new_ext(sudo.clone()).execute_with(|| {
        bind_sudo_ml_dsa(&sudo, &[0xf5; 32]);
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));

        // Classical context fails while frozen.
        assert!(
            EnsureAddressTruncatedNonZero::try_address_origin(
                &composite_h160,
                RuntimeOrigin::signed(composite.clone()),
            )
            .is_err()
        );
        // Safe derivative / multisig dispatched under outer PqKeys / HashedPq / HashedRotating succeeds.
        for kind in [
            pallet_pq_keys::PqAuthorization::PqKeys,
            pallet_pq_keys::PqAuthorization::HashedPq,
            pallet_pq_keys::PqAuthorization::HashedRotating,
        ] {
            pallet_pq_keys::with_pq_authorization_for(kind, Some(outer_pq.clone()), || {
                assert_eq!(
                    EnsureAddressTruncatedNonZero::try_address_origin(
                        &composite_h160,
                        RuntimeOrigin::signed(composite.clone()),
                    )
                    .ok(),
                    Some(composite.clone())
                );
                assert_eq!(
                    EnsureWithdrawAddressTruncatedNonZero::try_address_origin(
                        &composite_h160,
                        RuntimeOrigin::signed(composite.clone()),
                    )
                    .ok(),
                    Some(composite.clone())
                );
            });
        }
        // Migrated V1 account retains its truncated EVM route even via proxy (dispatched != outer).
        pallet_pq_keys::MigratedAccounts::<Runtime>::insert(&migrated_v1, ());
        assert_eq!(
            EnsureAddressTruncatedNonZero::try_address_origin(
                &migrated_h160,
                RuntimeOrigin::signed(migrated_v1.clone()),
            )
            .ok(),
            Some(migrated_v1)
        );
    });
}

#[test]
fn oversized_and_unbound_pq_extrinsics_fail_early_before_payload_encoding() {
    use sp_runtime::traits::Checkable;

    let sudo = AccountId::new([0xf6; 32]);
    let unbound = AccountId::new([0xf7; 32]);
    let bound = AccountId::new([0xf8; 32]);
    let ctx = frame_system::ChainContext::<Runtime>::default();

    new_ext(sudo).execute_with(|| {
        let pq_pub = ml_dsa_65_public_from_seed(&[0xf9; 32])
            .to_vec()
            .try_into()
            .unwrap();
        pallet_pq_keys::PqKeyOf::<Runtime>::insert(
            &bound,
            pallet_pq_keys::BoundPqKey {
                scheme: PqScheme::MlDsa65,
                public: pq_pub,
            },
        );
        // Oversized remark exceeding mandatory block length must fail with ExhaustsResources.
        let max_mandatory = *<Runtime as frame_system::Config>::BlockLength::get()
            .max
            .get(frame_support::dispatch::DispatchClass::Mandatory)
            as usize;
        let huge_call = RuntimeCall::System(frame_system::Call::remark {
            remark: vec![0u8; max_mandatory + 1],
        });
        let huge_xt = UncheckedExtrinsic::new_signed(
            huge_call.clone(),
            Address::Id(bound.clone()),
            Signature::PqMlDsa65 {
                signer: bound.clone(),
                sig: vec![0u8; 3309].try_into().unwrap(),
            },
            extension(0),
        );
        assert_eq!(
            huge_xt.check(&ctx).err(),
            Some(InvalidTransaction::ExhaustsResources.into())
        );

        let huge_p384 = UncheckedExtrinsic::new_signed(
            huge_call,
            Address::Id(bound.clone()),
            Signature::P384Rolling {
                pubkey: [0u8; 49],
                sig: [0u8; 96],
                next: H256::repeat_byte(1),
            },
            extension(0),
        );
        assert_eq!(
            huge_p384.check(&ctx).err(),
            Some(InvalidTransaction::ExhaustsResources.into())
        );

        // Unbound account fails early with BadProof.
        let small_call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
        let unbound_xt = UncheckedExtrinsic::new_signed(
            small_call,
            Address::Id(unbound.clone()),
            Signature::PqMlDsa65 {
                signer: unbound,
                sig: vec![0u8; 3309].try_into().unwrap(),
            },
            extension(0),
        );
        assert_eq!(
            unbound_xt.check(&ctx).err(),
            Some(InvalidTransaction::BadProof.into())
        );
    });
}

#[test]
fn scheduled_and_cancelled_aura_rotations_refresh_mev_shield_keys() {
    use frame_support::traits::OnInitialize;
    use node_subtensor_runtime::{Aura, AuraPalletIntrf};
    use pallet_admin_utils::AuraInterface;
    use sp_consensus_aura::AURA_ENGINE_ID;
    use sp_runtime::{Digest, DigestItem};
    use subtensor_pq_consensus::PqAuthorityId;

    let sudo = AccountId::new([0xfa; 32]);
    new_ext(sudo).execute_with(|| {
        let old_a = PqAuthorityId::Legacy([11; 32]);
        let old_b = PqAuthorityId::Legacy([12; 32]);
        let old_c = PqAuthorityId::Legacy([13; 32]);
        let new_a = PqAuthorityId::Legacy([14; 32]);
        let new_b = PqAuthorityId::Legacy([15; 32]);
        let new_c = PqAuthorityId::Legacy([16; 32]);

        let key_old_b: frame_support::BoundedVec<u8, _> = vec![0x31u8; 1184].try_into().unwrap();
        let key_old_c: frame_support::BoundedVec<u8, _> = vec![0x32u8; 1184].try_into().unwrap();
        let key_new_c: frame_support::BoundedVec<u8, _> = vec![0x42u8; 1184].try_into().unwrap();

        Aura::change_authorities(
            vec![old_a.clone(), old_b.clone(), old_c.clone()]
                .try_into()
                .unwrap(),
        );
        pallet_shield::AuthorKeys::<Runtime>::insert(&old_b, &key_old_b);
        pallet_shield::AuthorKeys::<Runtime>::insert(&old_c, &key_old_c);
        pallet_shield::AuthorKeys::<Runtime>::insert(&new_c, &key_new_c);

        // Slot 3: N+1 = slot 4 (idx 1), N+2 = slot 5 (idx 2).
        System::initialize(
            &3,
            &Default::default(),
            &Digest {
                logs: vec![DigestItem::PreRuntime(AURA_ENGINE_ID, 3u64.encode())],
            },
        );
        Aura::on_initialize(3);
        pallet_shield::PendingKey::<Runtime>::put(&key_old_b);
        pallet_shield::NextKey::<Runtime>::put(&key_old_c);

        // Scheduling activation at slot 5 (N+2) must immediately update NextKey to new_c
        // while keeping PendingKey as old_b (slot 4 is still old roster).
        assert!(AuraPalletIntrf::schedule_authorities_change(
            sp_consensus_aura::Slot::from(5u64),
            vec![new_a, new_b, new_c].try_into().unwrap(),
        ));
        assert_eq!(
            pallet_shield::PendingKey::<Runtime>::get(),
            Some(key_old_b.clone())
        );
        assert_eq!(pallet_shield::NextKey::<Runtime>::get(), Some(key_new_c));

        // Cancelling the scheduled rotation must immediately restore NextKey to old_c.
        AuraPalletIntrf::cancel_scheduled_authorities_change();
        assert_eq!(pallet_shield::PendingKey::<Runtime>::get(), Some(key_old_b));
        assert_eq!(pallet_shield::NextKey::<Runtime>::get(), Some(key_old_c));
    });
}

#[test]
fn ec_freeze_suspends_pre_freeze_proxy_announcements_and_limit_orders_for_frozen_owners() {
    use frame_support::{assert_ok, traits::Contains};
    use node_subtensor_runtime::AuthenticatedLimitOrderSignerFilter;
    use sp_runtime::traits::Hash;

    let sudo = AccountId::new([0xfb; 32]);
    let owner = AccountId::new([0xfc; 32]);
    let delegate = AccountId::new([0xfd; 32]);
    let relayer = AccountId::new([0xfe; 32]);

    new_ext(sudo.clone()).execute_with(|| {
        bind_sudo_ml_dsa(&sudo, &[0xff; 32]);
        for acct in [&owner, &delegate, &relayer] {
            let _ = Balances::make_free_balance_be(acct, TaoBalance::new(100_000_000_000));
        }
        // Pre-freeze: classical owner adds a delayed proxy, delegate announces a call.
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(owner.clone()),
            Address::Id(delegate.clone()),
            ProxyType::Any,
            1,
        ));
        let remark = RuntimeCall::System(frame_system::Call::remark {
            remark: b"pre-freeze".to_vec(),
        });
        let call_hash = sp_runtime::traits::BlakeTwo256::hash_of(&remark);
        assert_ok!(Proxy::announce(
            RuntimeOrigin::signed(delegate.clone()),
            Address::Id(owner.clone()),
            call_hash,
        ));
        System::set_block_number(5);

        // Before freeze, owner passes AuthenticatedLimitOrderSignerFilter.
        assert!(AuthenticatedLimitOrderSignerFilter::contains(&owner));

        // Enable EcFrozen: relayer CANNOT execute pre-freeze proxy announcement against frozen owner,
        // and frozen owner CANNOT settle previously approved limit orders!
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        assert_noop!(
            Proxy::proxy_announced(
                RuntimeOrigin::signed(relayer.clone()),
                Address::Id(delegate.clone()),
                Address::Id(owner.clone()),
                None,
                Box::new(remark.clone()),
            ),
            pallet_subtensor_proxy::Error::<Runtime>::AccountPolicyViolation
        );
        assert!(!AuthenticatedLimitOrderSignerFilter::contains(&owner));
        // Active PQ-bound Sudo still passes AuthenticatedLimitOrderSignerFilter during freeze.
        assert!(AuthenticatedLimitOrderSignerFilter::contains(&sudo));

        // Lifting EcFrozen restores execution.
        assert_ok!(PqKeys::set_ec_frozen(RuntimeOrigin::root(), false));
        assert!(AuthenticatedLimitOrderSignerFilter::contains(&owner));
        assert_ok!(Proxy::proxy_announced(
            RuntimeOrigin::signed(relayer),
            Address::Id(delegate),
            Address::Id(owner),
            None,
            Box::new(remark),
        ));
    });
}
