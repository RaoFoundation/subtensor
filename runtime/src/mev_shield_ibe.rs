use ark_ec::Group;
use ark_ff::Zero;
use ark_serialize::CanonicalDeserialize;
use codec::{DecodeLimit, Encode};
use fp_self_contained::SelfContainedCall;
use frame_support::{
    dispatch::{DispatchClass, DispatchInfo, GetDispatchInfo, extract_actual_weight},
    storage::{TransactionOutcome, with_transaction},
};
use pallet_evm::AddressMapping;
use pallet_shield::{
    DecryptedExtrinsicExecutor, IbeAppliedExtrinsic, IbeDecryptOutcome, IbeEncryptedTxDecryptor,
    IbeKeyVerifier,
};
use sp_core::H256;
use sp_runtime::{
    DispatchError,
    generic::Preamble,
    traits::{Applyable, Checkable, StaticLookup, UniqueSaturatedInto},
};
use sp_std::vec;
use stp_mev_shield_ibe::{
    COMPRESSED_MASTER_PUBLIC_KEY_LEN, IbeEncryptedExtrinsicV1, IbeEpochPublicKey,
    MEV_SHIELD_IBE_VERSION, block_identity_bytes,
};
use tle::{
    curves::drand::TinyBLS381,
    ibe::fullident::Identity,
    stream_ciphers::AESGCMStreamCipherProvider,
    tlock::{TLECiphertext, tld},
};
use w3f_bls::EngineBLS;

use crate::{ChainContext, Runtime, RuntimeCall, UncheckedExtrinsic};

const MAX_INNER_EXTRINSIC_DEPTH: u32 = 128;

type IbeRuntimePublicShare = <TinyBLS381 as EngineBLS>::PublicKeyGroup;
type IbeRuntimeIdentityKeyShare = <TinyBLS381 as EngineBLS>::SignatureGroup;

pub struct MevShieldIbeVerifier;

impl<HashT> IbeKeyVerifier<HashT> for MevShieldIbeVerifier
where
    HashT: Into<H256>,
{
    fn validate_public_key_point(point_bytes: &[u8]) -> bool {
        if point_bytes.len() != COMPRESSED_MASTER_PUBLIC_KEY_LEN {
            return false;
        }
        let mut slice = point_bytes;
        let Ok(point) = IbeRuntimePublicShare::deserialize_compressed(&mut slice) else {
            return false;
        };
        slice.is_empty() && !point.is_zero()
    }

    fn verify_block_identity_key(
        genesis_hash: HashT,
        epoch_key: &IbeEpochPublicKey,
        target_block: u64,
        identity_decryption_key: &[u8],
    ) -> bool {
        let genesis_hash: H256 = genesis_hash.into();
        let identity_bytes = block_identity_bytes(
            genesis_hash,
            epoch_key.epoch,
            target_block,
            epoch_key.key_id,
        );
        let identity = Identity::new(stp_mev_shield_ibe::IBE_DOMAIN, vec![identity_bytes]);
        let mut mpk_slice = epoch_key.master_public_key.as_slice();
        let Ok(master_public_key) = IbeRuntimePublicShare::deserialize_compressed(&mut mpk_slice)
        else {
            return false;
        };
        if !mpk_slice.is_empty() || master_public_key.is_zero() {
            return false;
        }
        let mut key_slice = identity_decryption_key;
        let Ok(identity_key) = IbeRuntimeIdentityKeyShare::deserialize_compressed(&mut key_slice)
        else {
            return false;
        };
        if !key_slice.is_empty() || identity_key.is_zero() {
            return false;
        }
        let q_id = identity.public::<TinyBLS381>();
        let g2 = <IbeRuntimePublicShare as Group>::generator();
        TinyBLS381::pairing(master_public_key, q_id) == TinyBLS381::pairing(g2, identity_key)
    }
}

pub struct MevShieldIbeDecryptor;

impl IbeEncryptedTxDecryptor<UncheckedExtrinsic> for MevShieldIbeDecryptor {
    fn decrypt(data: &[u8]) -> IbeDecryptOutcome<UncheckedExtrinsic> {
        let Ok(envelope) = IbeEncryptedExtrinsicV1::decode_v2(data) else {
            return IbeDecryptOutcome::InvalidAfterKeyAvailable;
        };

        if envelope.version != MEV_SHIELD_IBE_VERSION {
            return IbeDecryptOutcome::InvalidAfterKeyAvailable;
        }

        let current_block: u64 =
            frame_system::Pallet::<Runtime>::block_number().unique_saturated_into();

        if current_block < envelope.target_block {
            return IbeDecryptOutcome::NotReady;
        }

        let Some(block_key) = pallet_shield::Pallet::<Runtime>::ibe_block_decryption_key(
            envelope.epoch,
            envelope.target_block,
            envelope.key_id,
        ) else {
            return IbeDecryptOutcome::NotReady;
        };

        let Ok(ciphertext) =
            TLECiphertext::<TinyBLS381>::deserialize_compressed(&mut &envelope.ciphertext[..])
        else {
            return IbeDecryptOutcome::InvalidAfterKeyAvailable;
        };

        let Ok(identity_key) = <TinyBLS381 as EngineBLS>::SignatureGroup::deserialize_compressed(
            &mut &block_key.identity_decryption_key[..],
        ) else {
            return IbeDecryptOutcome::InvalidAfterKeyAvailable;
        };

        let Ok(plaintext) = tld::<TinyBLS381, AESGCMStreamCipherProvider>(ciphertext, identity_key)
        else {
            return IbeDecryptOutcome::InvalidAfterKeyAvailable;
        };

        if stp_mev_shield_ibe::plaintext_commitment(&plaintext) != envelope.commitment {
            return IbeDecryptOutcome::InvalidAfterKeyAvailable;
        }

        // Reject both deeply nested calls (WASM stack overflow DoS) and trailing bytes
        // (commitment malleability).
        let Ok(inner_xt) = UncheckedExtrinsic::decode_all_with_depth_limit(
            MAX_INNER_EXTRINSIC_DEPTH,
            &mut &plaintext[..],
        ) else {
            return IbeDecryptOutcome::InvalidAfterKeyAvailable;
        };

        IbeDecryptOutcome::Ready(inner_xt)
    }
}

pub struct MevShieldInnerExtrinsicExecutor;
impl DecryptedExtrinsicExecutor<<Runtime as frame_system::Config>::AccountId, UncheckedExtrinsic>
    for MevShieldInnerExtrinsicExecutor
{
    fn is_authorized_submitter(
        outer_submitter: &<Runtime as frame_system::Config>::AccountId,
        inner: &UncheckedExtrinsic,
    ) -> bool {
        match inner.0.preamble {
            Preamble::Signed(ref address, _, _) => {
                let Ok(inner_signer) =
                    <Runtime as frame_system::Config>::Lookup::lookup(address.clone())
                else {
                    return false;
                };
                pallet_shield::Pallet::<Runtime>::is_authorized_shield_submission(
                    outer_submitter,
                    &inner_signer,
                    &inner.0.function,
                )
            }
            Preamble::Bare(_) => {
                // Allow Frontier self-contained Ethereum transactions when the outer
                // submitter matches the mapped Ethereum signer account, while rejecting
                // ordinary unsigned / bare extrinsics and preventing third-party hijacking
                // of public-mempool Ethereum transactions.
                if !inner.0.function.is_self_contained() {
                    return false;
                }
                let Some(Ok(eth_signer)) = inner.0.function.check_self_contained() else {
                    return false;
                };
                let mapped_account =
                    <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(eth_signer);
                *outer_submitter == mapped_account
            }
            _ => false,
        }
    }

    fn dispatch_info(inner: &UncheckedExtrinsic) -> Option<DispatchInfo> {
        Some(inner.0.function.get_dispatch_info())
    }

    fn apply(inner: UncheckedExtrinsic) -> IbeAppliedExtrinsic {
        let encoded = inner.encode();
        let encoded_len = encoded.len();
        let fallback_weight = Self::dispatch_info(&inner)
            .map(|info| info.call_weight)
            .unwrap_or_default();

        // Execute directly via `Checkable::check` + `Applyable::apply` inside an atomic
        // `with_transaction` boundary instead of `Executive::apply_extrinsic`:
        // 1. Does NOT call `frame_system::note_extrinsic` / `note_applied_extrinsic`,
        //    preserving `header.extrinsics_root`, `EXTRINSIC_INDEX`, and `ExecutionPhase`.
        // 2. Does NOT prematurely trigger `Executive::inherents_applied()` / `on_poll`
        //    before `Timestamp::set`.
        // 3. Atomically rolls back any partial transaction-extension state (e.g., nonce
        //    increments) if a later extension fails with `TransactionValidityError`.
        // 4. Tracks actual post-dispatch weight and avoids double-counting weight already
        //    recorded in `frame_system::BlockWeight` by `CheckWeight`.
        let before_block_weight = frame_system::Pallet::<Runtime>::block_weight().total();
        let outcome: Result<(bool, frame_support::weights::Weight), DispatchError> =
            with_transaction(|| {
                let checked = match Checkable::check(inner, &ChainContext::default()) {
                    Ok(xt) => xt,
                    Err(_) => {
                        return TransactionOutcome::Rollback(Err(DispatchError::Other(
                            "InvalidInnerExtrinsic",
                        )));
                    }
                };
                let dispatch_info = checked.get_dispatch_info();
                if dispatch_info.class == DispatchClass::Mandatory {
                    return TransactionOutcome::Rollback(Err(DispatchError::Other(
                        "MandatoryInnerExtrinsicNotAllowed",
                    )));
                }
                match Applyable::apply::<Runtime>(checked, &dispatch_info, encoded_len) {
                    Ok(dispatch_result) => {
                        let actual_weight = extract_actual_weight(&dispatch_result, &dispatch_info);
                        TransactionOutcome::Commit(Ok((dispatch_result.is_ok(), actual_weight)))
                    }
                    Err(_) => TransactionOutcome::Rollback(Err(DispatchError::Other(
                        "InnerExtrinsicApplyFailed",
                    ))),
                }
            });
        let after_block_weight = frame_system::Pallet::<Runtime>::block_weight().total();
        let already_accounted = after_block_weight.saturating_sub(before_block_weight);

        match outcome {
            Ok((success, actual_weight)) => IbeAppliedExtrinsic {
                consumed_weight: actual_weight,
                unaccounted_weight: actual_weight.saturating_sub(already_accounted),
                success,
            },
            Err(_) => IbeAppliedExtrinsic {
                consumed_weight: fallback_weight,
                unaccounted_weight: fallback_weight.saturating_sub(already_accounted),
                success: false,
            },
        }
    }
}

/// Legacy queue decryptor kept for non-v2 queued payloads. v1 live shielding
/// still uses the existing author-side unshielding path and is not routed here.
pub struct LegacyDeferredRuntimeCallDecryptor;

impl pallet_shield::ExtrinsicDecryptor<RuntimeCall> for LegacyDeferredRuntimeCallDecryptor {
    fn decrypt(_data: &[u8]) -> Result<RuntimeCall, DispatchError> {
        Err(DispatchError::Other(
            "Legacy deferred runtime call decryptor disabled",
        ))
    }
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]
mod tests {
    use super::*;
    use alloc::boxed::Box;
    use frame_support::traits::InstanceFilter;
    use sp_runtime::{MultiSignature, generic::Era};
    use subtensor_runtime_common::{AccountId, ProxyType, TaoBalance};

    use crate::{
        Address, BalancesCall, SystemCall, TxExtension, check_mortality, check_nonce,
        sudo_wrapper::SudoTransactionExtension,
        transaction_payment_wrapper::ChargeTransactionPaymentWrapper,
    };

    fn dummy_signed_extrinsic(signer: AccountId, call: RuntimeCall) -> UncheckedExtrinsic {
        let extra: TxExtension = (
            (
                frame_system::CheckNonZeroSender::<Runtime>::new(),
                frame_system::CheckSpecVersion::<Runtime>::new(),
                frame_system::CheckTxVersion::<Runtime>::new(),
                frame_system::CheckGenesis::<Runtime>::new(),
                check_mortality::CheckMortality::<Runtime>::from(Era::Immortal),
                check_nonce::CheckNonce::<Runtime>::from(0u32).into(),
                frame_system::CheckWeight::<Runtime>::new(),
            ),
            (
                ChargeTransactionPaymentWrapper::new(TaoBalance::new(0)),
                SudoTransactionExtension::<Runtime>::new(),
                pallet_shield::CheckShieldedTxValidity::<Runtime>::new(),
                pallet_subtensor::SubtensorTransactionExtension::<Runtime>::new(),
                pallet_drand::drand_priority::DrandPriority::<Runtime>::new(),
            ),
            frame_metadata_hash_extension::CheckMetadataHash::<Runtime>::new(false),
        );
        let signature = MultiSignature::Sr25519(sp_core::sr25519::Signature::from_raw([0u8; 64]));
        UncheckedExtrinsic::new_signed(call, Address::Id(signer), signature, extra)
    }

    // Verifies runtime UncheckedExtrinsic authorization: blocks MEV bots from wrapping
    // unshielded or unsigned extrinsics while preserving self-submission and third-party
    // relay opt-in (`MevShield::shieldable`), and ensures `ProxyType` filters cannot be
    // bypassed through `MevShield::shieldable`.
    // PROTECTED_REGRESSION: changes require explicit human approval.
    #[test]
    fn regression_runtime_executor_blocks_unshielded_hijack_and_allows_shieldable_relays() {
        let victim = AccountId::from([1u8; 32]);
        let attacker = AccountId::from([2u8; 32]);
        let relay = AccountId::from([3u8; 32]);
        let recipient = AccountId::from([4u8; 32]);

        let transfer_call = RuntimeCall::Balances(BalancesCall::transfer_keep_alive {
            dest: Address::Id(recipient),
            value: TaoBalance::new(100),
        });

        let plain_xt = dummy_signed_extrinsic(victim.clone(), transfer_call.clone());
        assert!(MevShieldInnerExtrinsicExecutor::is_authorized_submitter(
            &victim, &plain_xt
        ));
        assert!(!MevShieldInnerExtrinsicExecutor::is_authorized_submitter(
            &attacker, &plain_xt
        ));

        let bare_xt = UncheckedExtrinsic::new_bare(RuntimeCall::System(SystemCall::remark {
            remark: vec![1],
        }));
        assert!(!MevShieldInnerExtrinsicExecutor::is_authorized_submitter(
            &attacker, &bare_xt
        ));

        let open_shieldable_xt = dummy_signed_extrinsic(
            victim.clone(),
            RuntimeCall::MevShield(pallet_shield::Call::shieldable {
                relayer: None,
                call: Box::new(transfer_call.clone()),
            }),
        );
        assert!(MevShieldInnerExtrinsicExecutor::is_authorized_submitter(
            &relay,
            &open_shieldable_xt
        ));

        let pinned_shieldable_xt = dummy_signed_extrinsic(
            victim,
            RuntimeCall::MevShield(pallet_shield::Call::shieldable {
                relayer: Some(relay.clone()),
                call: Box::new(transfer_call.clone()),
            }),
        );
        assert!(MevShieldInnerExtrinsicExecutor::is_authorized_submitter(
            &relay,
            &pinned_shieldable_xt
        ));
        assert!(!MevShieldInnerExtrinsicExecutor::is_authorized_submitter(
            &attacker,
            &pinned_shieldable_xt
        ));

        // `NonTransfer` proxy must still reject balance transfers wrapped in `shieldable`.
        let wrapped_transfer = RuntimeCall::MevShield(pallet_shield::Call::shieldable {
            relayer: None,
            call: Box::new(transfer_call),
        });
        assert!(!ProxyType::NonTransfer.filter(&wrapped_transfer));
    }

    fn real_signed_extrinsic(
        pair: &sp_core::sr25519::Pair,
        nonce: u32,
        call: RuntimeCall,
    ) -> UncheckedExtrinsic {
        use sp_core::Pair;
        let signer = AccountId::from(pair.public().0);
        let extra: TxExtension = (
            (
                frame_system::CheckNonZeroSender::<Runtime>::new(),
                frame_system::CheckSpecVersion::<Runtime>::new(),
                frame_system::CheckTxVersion::<Runtime>::new(),
                frame_system::CheckGenesis::<Runtime>::new(),
                check_mortality::CheckMortality::<Runtime>::from(Era::Immortal),
                check_nonce::CheckNonce::<Runtime>::from(nonce).into(),
                frame_system::CheckWeight::<Runtime>::new(),
            ),
            (
                ChargeTransactionPaymentWrapper::new(TaoBalance::new(0)),
                SudoTransactionExtension::<Runtime>::new(),
                pallet_shield::CheckShieldedTxValidity::<Runtime>::new(),
                pallet_subtensor::SubtensorTransactionExtension::<Runtime>::new(),
                pallet_drand::drand_priority::DrandPriority::<Runtime>::new(),
            ),
            frame_metadata_hash_extension::CheckMetadataHash::<Runtime>::new(false),
        );
        let payload = crate::SignedPayload::new(call.clone(), extra.clone())
            .expect("signed payload constructs");
        let signature =
            payload.using_encoded(|encoded| MultiSignature::Sr25519(pair.sign(encoded)));
        UncheckedExtrinsic::new_signed(call, Address::Id(signer), signature, extra)
    }

    #[test]
    fn runtime_verifier_rejects_zero_mpk_and_zero_identity_key() {
        use ark_serialize::CanonicalSerialize;
        use stp_mev_shield_ibe::{BoundedDkgPublicShareAtoms, BoundedMasterPublicKey};

        let mut zero_g2 = alloc::vec::Vec::new();
        IbeRuntimePublicShare::zero()
            .serialize_compressed(&mut zero_g2)
            .unwrap();
        assert!(
            !<MevShieldIbeVerifier as IbeKeyVerifier<H256>>::validate_public_key_point(&zero_g2)
        );

        let mut zero_g1 = alloc::vec::Vec::new();
        IbeRuntimeIdentityKeyShare::zero()
            .serialize_compressed(&mut zero_g1)
            .unwrap();

        let bad_epoch_key = IbeEpochPublicKey {
            epoch: 0,
            key_id: [1u8; 16],
            master_public_key: BoundedMasterPublicKey::try_from(zero_g2).unwrap(),
            total_weight: 1,
            threshold_weight: 1,
            public_atoms: BoundedDkgPublicShareAtoms::default(),
            first_block: 0,
            last_block: 100,
        };
        assert!(!MevShieldIbeVerifier::verify_block_identity_key(
            H256::repeat_byte(9),
            &bad_epoch_key,
            2,
            &zero_g1,
        ));
    }

    #[test]
    fn runtime_executor_authorizes_self_contained_evm_only_for_mapped_signer() {
        use sp_core::Pair;

        let pair = sp_core::ecdsa::Pair::from_seed(&[0x33u8; 32]);
        let msg = ethereum::LegacyTransactionMessage {
            nonce: sp_core::U256::zero(),
            gas_price: sp_core::U256::from(1_000_000_000u64),
            gas_limit: sp_core::U256::from(21_000u64),
            action: ethereum::TransactionAction::Call(sp_core::H160::repeat_byte(0x42)),
            value: sp_core::U256::zero(),
            input: alloc::vec::Vec::new(),
            chain_id: Some(945),
        };
        let sig = pair.sign_prehashed(&msg.hash().0);
        let v = 945u64 * 2 + 35 + u64::from(sig.0[64]);
        let tx = ethereum::TransactionV2::Legacy(ethereum::LegacyTransaction {
            nonce: msg.nonce,
            gas_price: msg.gas_price,
            gas_limit: msg.gas_limit,
            action: msg.action,
            value: msg.value,
            input: msg.input,
            signature: ethereum::legacy::TransactionSignature::new(
                v,
                H256::from_slice(&sig.0[0..32]),
                H256::from_slice(&sig.0[32..64]),
            )
            .expect("valid EIP-155 signature"),
        });

        let call = RuntimeCall::Ethereum(pallet_ethereum::Call::transact {
            transaction: tx.into(),
        });
        let eth_signer = call
            .check_self_contained()
            .expect("self-contained call")
            .expect("valid EVM signature");
        let mapped_account =
            <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(eth_signer);
        let attacker = AccountId::from([0x99u8; 32]);
        assert_ne!(mapped_account, attacker);

        let bare_eth_xt = UncheckedExtrinsic::new_bare(call);
        assert!(MevShieldInnerExtrinsicExecutor::is_authorized_submitter(
            &mapped_account,
            &bare_eth_xt
        ));
        assert!(!MevShieldInnerExtrinsicExecutor::is_authorized_submitter(
            &attacker,
            &bare_eth_xt
        ));
    }

    #[test]
    fn runtime_filters_enforce_proxy_no_nesting_and_safe_mode_through_shieldable() {
        use frame_support::traits::Contains;
        use pallet_shield::ConditionalIbeCondition;

        let submit_call = RuntimeCall::MevShield(pallet_shield::Call::submit_encrypted {
            ciphertext: Default::default(),
        });
        let store_call = RuntimeCall::MevShield(pallet_shield::Call::store_encrypted {
            encrypted_call: Default::default(),
        });
        let cond_call = RuntimeCall::MevShield(pallet_shield::Call::submit_conditional_encrypted {
            ciphertext: Default::default(),
            condition: ConditionalIbeCondition::AtBlock { block: 10 },
            lifetime_blocks: 5,
        });
        for call in [&submit_call, &store_call, &cond_call] {
            assert!(!ProxyType::NonTransfer.filter(call));
            assert!(!ProxyType::NonFungible.filter(call));
        }

        // `NoNestingCallFilter` must reject nested batches hidden inside `MevShield::shieldable`.
        let inner_batch = RuntimeCall::Utility(crate::pallet_utility::Call::batch {
            calls: alloc::vec::Vec::new(),
        });
        let nested_in_shieldable = RuntimeCall::MevShield(pallet_shield::Call::shieldable {
            relayer: None,
            call: Box::new(RuntimeCall::Utility(crate::pallet_utility::Call::batch {
                calls: vec![inner_batch.clone()],
            })),
        });
        assert!(!crate::NoNestingCallFilter::contains(&nested_in_shieldable));

        let shieldable_batch_inside_batch =
            RuntimeCall::Utility(crate::pallet_utility::Call::batch {
                calls: vec![RuntimeCall::MevShield(pallet_shield::Call::shieldable {
                    relayer: None,
                    call: Box::new(inner_batch),
                })],
            });
        assert!(!crate::NoNestingCallFilter::contains(
            &shieldable_batch_inside_batch
        ));

        let safe_shieldable = RuntimeCall::MevShield(pallet_shield::Call::shieldable {
            relayer: None,
            call: Box::new(RuntimeCall::System(SystemCall::remark { remark: vec![1] })),
        });
        assert!(crate::NoNestingCallFilter::contains(&safe_shieldable));
        assert!(crate::SafeModeWhitelistedCalls::contains(&safe_shieldable));

        let non_whitelisted_shieldable = RuntimeCall::MevShield(pallet_shield::Call::shieldable {
            relayer: None,
            call: Box::new(RuntimeCall::Balances(BalancesCall::transfer_keep_alive {
                dest: Address::Id(AccountId::from([5u8; 32])),
                value: TaoBalance::new(100),
            })),
        });
        assert!(!crate::SafeModeWhitelistedCalls::contains(
            &non_whitelisted_shieldable
        ));
    }

    #[test]
    fn runtime_executive_on_initialize_preserves_extrinsics_root_and_allows_timestamp_set() {
        use ark_serialize::CanonicalSerialize;
        use core::ops::Mul;
        use frame_support::traits::Currency;
        use rand_chacha::{ChaCha20Rng, rand_core::SeedableRng};
        use sp_core::Pair;
        use sp_runtime::{
            Digest, DigestItem, StateVersion,
            traits::{BlakeTwo256, Hash as HashT, Header as HeaderT},
        };
        use stp_mev_shield_ibe::{
            BoundedDkgPublicShareAtoms, BoundedIbeBlockDecryptionKeys, BoundedMasterPublicKey,
            IBE_BLOCK_DECRYPTION_KEYS_ENGINE_ID, IbeBlockDecryptionKeyPreRuntimeDigestData,
            IbeBlockDecryptionKeyV1, IbeEncryptedExtrinsicV1,
        };
        use tle::tlock::tle;

        let mut ext = sp_io::TestExternalities::new_empty();
        ext.execute_with(|| {
            let genesis_hash = H256::repeat_byte(0x11);
            frame_system::BlockHash::<Runtime>::insert(0u32, genesis_hash);
            pallet_aura::Authorities::<Runtime>::put(
                frame_support::BoundedVec::try_from(vec![
                    sp_consensus_aura::sr25519::AuthorityId::from(
                        sp_core::sr25519::Public::from_raw([1u8; 32]),
                    ),
                ])
                .unwrap(),
            );

            let sender_pair = sp_core::sr25519::Pair::from_seed(&[0x44u8; 32]);
            let sender = AccountId::from(sender_pair.public().0);
            let _ = crate::Balances::deposit_creating(&sender, TaoBalance::new(10_000_000_000));

            // Create a real BLS12-381 keypair and install Epoch 0 key.
            let sk = <TinyBLS381 as EngineBLS>::Scalar::from(42u64);
            let mpk = <IbeRuntimePublicShare as Group>::generator().mul(sk);
            let mut mpk_bytes = alloc::vec::Vec::new();
            mpk.serialize_compressed(&mut mpk_bytes).unwrap();
            let key_id = [0x22u8; 16];
            let epoch_key = IbeEpochPublicKey {
                epoch: 0,
                key_id,
                master_public_key: BoundedMasterPublicKey::try_from(mpk_bytes).unwrap(),
                total_weight: 1,
                threshold_weight: 1,
                public_atoms: BoundedDkgPublicShareAtoms::default(),
                first_block: 0,
                last_block: 100,
            };
            pallet_shield::IbeEpochKeys::<Runtime>::insert(0u64, epoch_key);

            // Build block 1 so parent hash at height 1 exists on-chain.
            let mut digest_1 = Digest::default();
            digest_1.push(DigestItem::PreRuntime(
                sp_consensus_aura::AURA_ENGINE_ID,
                sp_consensus_aura::Slot::from(1u64).encode(),
            ));
            let header_1 =
                crate::Header::new(1, H256::zero(), H256::zero(), genesis_hash, digest_1);
            crate::Executive::initialize_block(&header_1);
            let ts_1 =
                UncheckedExtrinsic::new_bare(RuntimeCall::Timestamp(pallet_timestamp::Call::set {
                    now: 12_000,
                }));
            assert_eq!(crate::Executive::apply_extrinsic(ts_1), Ok(Ok(())));

            // Encrypt a real signed `System::remark` for target_block = 2 and submit via `store_encrypted`.
            let inner_xt = real_signed_extrinsic(
                &sender_pair,
                0,
                RuntimeCall::System(SystemCall::remark {
                    remark: b"mev-shield-v2-e2e".to_vec(),
                }),
            );
            let plaintext = inner_xt.encode();
            let id_bytes = stp_mev_shield_ibe::block_identity_bytes(genesis_hash, 0, 2, key_id);
            let identity = Identity::new(stp_mev_shield_ibe::IBE_DOMAIN, vec![id_bytes]);
            let mut rng = ChaCha20Rng::from_seed([0x55u8; 32]);
            let ct = tle::<TinyBLS381, AESGCMStreamCipherProvider, _>(
                mpk,
                [0x66u8; 32],
                &plaintext,
                identity.clone(),
                &mut rng,
            )
            .expect("IBE encrypt succeeds");
            let mut ct_bytes = alloc::vec::Vec::new();
            ct.serialize_compressed(&mut ct_bytes).unwrap();
            let envelope = IbeEncryptedExtrinsicV1 {
                magic: stp_mev_shield_ibe::MEV_SHIELD_IBE_MAGIC,
                version: MEV_SHIELD_IBE_VERSION,
                epoch: 0,
                target_block: 2,
                key_id,
                commitment: stp_mev_shield_ibe::plaintext_commitment(&plaintext),
                ciphertext: ct_bytes,
            };
            let v2_bytes: frame_support::BoundedVec<u8, pallet_shield::MaxEncryptedCallSize> =
                envelope.encode().try_into().unwrap();
            assert_eq!(
                pallet_shield::Pallet::<Runtime>::store_encrypted(
                    crate::RuntimeOrigin::signed(sender.clone()),
                    v2_bytes,
                ),
                Ok(())
            );

            let finalized_header_1 = crate::Executive::finalize_block();
            let block_1_hash = finalized_header_1.hash();

            // Derive the real BLS12-381 block identity decryption key for target_block = 2.
            let q_id = identity.public::<TinyBLS381>();
            let sk_id = q_id.mul(sk);
            let mut sk_id_bytes = alloc::vec::Vec::new();
            sk_id.serialize_compressed(&mut sk_id_bytes).unwrap();
            let block_key = IbeBlockDecryptionKeyV1 {
                version: MEV_SHIELD_IBE_VERSION,
                epoch: 0,
                target_block: 2,
                key_id,
                finalized_ordering_block_number: 1,
                finalized_ordering_block_hash: block_1_hash,
                identity_decryption_key: sk_id_bytes.try_into().unwrap(),
            };
            let digest_payload = IbeBlockDecryptionKeyPreRuntimeDigestData {
                keys: BoundedIbeBlockDecryptionKeys::try_from(vec![block_key]).unwrap(),
            }
            .encode();
            let mut digest_2 = Digest::default();
            digest_2.push(DigestItem::PreRuntime(
                sp_consensus_aura::AURA_ENGINE_ID,
                sp_consensus_aura::Slot::from(2u64).encode(),
            ));
            digest_2.push(DigestItem::PreRuntime(
                IBE_BLOCK_DECRYPTION_KEYS_ENGINE_ID,
                digest_payload,
            ));

            // Initialize block 2 — `on_initialize` decrypts & executes `inner_xt`!
            let header_2 =
                crate::Header::new(2, H256::zero(), H256::zero(), block_1_hash, digest_2);
            crate::Executive::initialize_block(&header_2);

            // Inner extrinsic must have executed (nonce incremented from 0 -> 1)...
            assert_eq!(frame_system::Pallet::<Runtime>::account_nonce(&sender), 1);
            // ...WITHOUT advancing extrinsic_index past 0 or blocking `Timestamp::set` inherent!
            assert_eq!(frame_system::Pallet::<Runtime>::extrinsic_index(), Some(0));

            let ts_2 =
                UncheckedExtrinsic::new_bare(RuntimeCall::Timestamp(pallet_timestamp::Call::set {
                    now: 24_000,
                }));
            assert_eq!(crate::Executive::apply_extrinsic(ts_2.clone()), Ok(Ok(())));

            // Finalized header's `extrinsics_root` must match ONLY the body extrinsics (`[ts_2]`)!
            let finalized_header_2 = crate::Executive::finalize_block();
            let expected_extrinsics_root =
                BlakeTwo256::ordered_trie_root(vec![ts_2.encode()], StateVersion::V1);
            assert_eq!(
                *finalized_header_2.extrinsics_root(),
                expected_extrinsics_root
            );
        });
    }

    #[test]
    fn runtime_executor_rolls_back_nonce_on_failed_transaction_extension() {
        use sp_core::Pair;

        let mut ext = sp_io::TestExternalities::new_empty();
        ext.execute_with(|| {
            frame_system::BlockHash::<Runtime>::insert(0u32, H256::repeat_byte(0x11));
            // Zero-balance account: passes CheckNonce, fails ChargeTransactionPayment.
            let unfunded_pair = sp_core::sr25519::Pair::from_seed(&[0x77u8; 32]);
            let unfunded = AccountId::from(unfunded_pair.public().0);
            let xt = real_signed_extrinsic(
                &unfunded_pair,
                0,
                RuntimeCall::System(SystemCall::remark {
                    remark: vec![1, 2, 3],
                }),
            );
            let applied = MevShieldInnerExtrinsicExecutor::apply(xt);
            assert!(!applied.success);
            assert_eq!(frame_system::Pallet::<Runtime>::account_nonce(&unfunded), 0);
        });
    }
}
