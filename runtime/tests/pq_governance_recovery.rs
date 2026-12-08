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
