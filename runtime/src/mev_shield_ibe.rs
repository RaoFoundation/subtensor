use ark_ec::Group;
use ark_ff::Zero;
use ark_serialize::CanonicalDeserialize;
use codec::{DecodeLimit, Encode};
use fp_evm::{ExitReason, PrecompileSet};
use fp_self_contained::SelfContainedCall;
use frame_support::{
    dispatch::{DispatchClass, DispatchInfo, GetDispatchInfo, extract_actual_weight},
    storage::{TransactionOutcome, with_transaction},
    traits::Get,
    weights::Weight,
};
use pallet_evm::{AddressMapping, GasWeightMapping, Runner};
use pallet_shield::{
    ConditionEvalOutcome, ConditionEvaluator, ConditionValidationError, ConditionalIbeCondition,
    ConditionalLeaf, DecryptedExtrinsicExecutor, IbeAppliedExtrinsic, IbeDecryptOutcome,
    IbeEncryptedTxDecryptor, IbeKeyVerifier, TriggerMode,
};
use sp_core::{H160, H256, U256};
use sp_runtime::{
    DispatchError,
    generic::Preamble,
    traits::{Applyable, Checkable, StaticLookup, UniqueSaturatedInto},
};
use sp_std::{vec, vec::Vec};
use stp_mev_shield_ibe::{
    COMPRESSED_MASTER_PUBLIC_KEY_LEN, IbeEncryptedExtrinsicV1, IbeEpochPublicKey, IbeIdentityKind,
    MEV_SHIELD_IBE_VERSION, identity_bytes, identity_domain,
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

/// Minimal 40-byte EVM bytecode trampoline enforcing true EVM `STATICCALL` (`0xFA`).
///
/// Calldata layout: `[0u8; 12] || target (20 bytes) || inner_input (N bytes)`.
/// Executes `STATICCALL(GAS, target, inner_input)` and forwards either `RETURN` or `REVERT`
/// with the exact returndata. Any state-mutating opcode (`SSTORE`, `LOG*`, `CREATE`, `CREATE2`,
/// `SELFDESTRUCT`, `CALL` with value) or mutating Subtensor precompile (`handle.is_static()`)
/// fails deterministically inside the EVM frame.
const STATICCALL_TRAMPOLINE_CODE: &[u8] = &[
    0x60, 0x20, // PUSH1 32
    0x36, // CALLDATASIZE
    0x03, // SUB               -> [argsSize]
    0x80, // DUP1              -> [argsSize, argsSize]
    0x60, 0x20, // PUSH1 32
    0x60, 0x00, // PUSH1 0
    0x37, // CALLDATACOPY      -> mem[0..argsSize] = calldata[32..]
    0x60, 0x00, // PUSH1 0 (retSize)
    0x60, 0x00, // PUSH1 0 (retOffset)
    0x82, // DUP3 (argsSize)
    0x60, 0x00, // PUSH1 0 (argsOffset)
    0x60, 0x00, // PUSH1 0
    0x35, // CALLDATALOAD      -> addr
    0x5A, // GAS
    0xFA, // STATICCALL        -> [success, argsSize]
    0x3D, // RETURNDATASIZE
    0x60, 0x00, // PUSH1 0
    0x60, 0x00, // PUSH1 0
    0x3E, // RETURNDATACOPY
    0x60, 0x23, // PUSH1 35 (ok_pc)
    0x57, // JUMPI
    0x3D, // RETURNDATASIZE
    0x60, 0x00, // PUSH1 0
    0xFD, // REVERT
    0x5B, // JUMPDEST (pc = 35 = 0x23)
    0x3D, // RETURNDATASIZE
    0x60, 0x00, // PUSH1 0
    0xF3, // RETURN
];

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
        Self::verify_identity_key(
            genesis_hash,
            epoch_key,
            target_block,
            IbeIdentityKind::Block,
            identity_decryption_key,
        )
    }

    fn verify_identity_key(
        genesis_hash: HashT,
        epoch_key: &IbeEpochPublicKey,
        target_block: u64,
        identity_kind: IbeIdentityKind,
        identity_decryption_key: &[u8],
    ) -> bool {
        let genesis_hash: H256 = genesis_hash.into();
        let domain = identity_domain(identity_kind);
        let id_bytes = identity_bytes(
            genesis_hash,
            epoch_key.epoch,
            target_block,
            epoch_key.key_id,
            identity_kind,
        );
        let identity = Identity::new(domain, vec![id_bytes]);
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

impl MevShieldIbeDecryptor {
    fn decrypt_with_identity_key(
        envelope: &IbeEncryptedExtrinsicV1,
        identity_key_bytes: &[u8],
    ) -> IbeDecryptOutcome<UncheckedExtrinsic> {
        let Ok(ciphertext) =
            TLECiphertext::<TinyBLS381>::deserialize_compressed(&mut &envelope.ciphertext[..])
        else {
            return IbeDecryptOutcome::InvalidAfterKeyAvailable;
        };

        let Ok(identity_key) = <TinyBLS381 as EngineBLS>::SignatureGroup::deserialize_compressed(
            &mut &identity_key_bytes[..],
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

        Self::decrypt_with_identity_key(&envelope, block_key.identity_decryption_key.as_slice())
    }

    fn decrypt_conditional(
        data: &[u8],
        condition_hash: H256,
    ) -> IbeDecryptOutcome<UncheckedExtrinsic> {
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

        let Some(cond_key) = pallet_shield::Pallet::<Runtime>::ibe_conditional_decryption_key(
            envelope.epoch,
            envelope.key_id,
            envelope.target_block,
            condition_hash,
        ) else {
            return IbeDecryptOutcome::NotReady;
        };

        Self::decrypt_with_identity_key(&envelope, cond_key.identity_decryption_key.as_slice())
    }
}

/// Deterministic sentinel address used transiently inside a rolled-back storage
/// transaction to invoke arbitrary user EVM targets under EVM `STATICCALL` (`0xFA`).
pub fn staticcall_trampoline_address() -> H160 {
    let digest = sp_core::blake2_256(b"bittensor.mev-shield.v2.staticcall-trampoline");
    H160::from_slice(&digest[..20])
}

/// Generic runtime evaluator for user-supplied MEV Shield v2 conditional predicates:
/// - `AtBlock`: zero-overhead block-height gate
/// - `StorageCompare`: whitelisted native Substrate storage predicate
/// - `EvmStaticCall`: arbitrary Solidity / Subtensor-precompile `view` call via `STATICCALL` + rollback
/// - `Combinator`: flat short-circuiting `All`/`Any`/`Not` composition over up to 8 leaves
pub struct RuntimeConditionEvaluator;

impl RuntimeConditionEvaluator {
    fn evm_calldata_gas(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0u64, |acc, &b| {
            acc.saturating_add(if b == 0 { 4 } else { 16 })
        })
    }

    fn outer_trampoline_gas(target: H160, input: &[u8], inner_gas_limit: u64) -> u64 {
        let calldata_gas = 12u64
            .saturating_mul(4)
            .saturating_add(Self::evm_calldata_gas(target.as_bytes()))
            .saturating_add(Self::evm_calldata_gas(input));
        21_000u64
            .saturating_add(calldata_gas)
            .saturating_add(4_000)
            .saturating_add(inner_gas_limit)
            .saturating_add(inner_gas_limit / 63)
    }

    fn evm_eval_weight(target: H160, input: &[u8], inner_gas_limit: u64) -> Weight {
        let outer_gas = Self::outer_trampoline_gas(target, input, inner_gas_limit);
        let mapped =
            <Runtime as pallet_evm::Config>::GasWeightMapping::gas_to_weight(outer_gas, true);
        let proof_size = mapped.proof_size().max(
            inner_gas_limit
                .saturating_mul(pallet_shield::CONDITIONAL_EVM_PROOF_SIZE_PER_GAS)
                .saturating_add(8_192),
        );
        Weight::from_parts(
            mapped
                .ref_time()
                .saturating_add(pallet_shield::CONDITIONAL_EVM_BASE_OVERHEAD_REF_TIME),
            proof_size,
        )
    }

    fn is_evm_callable(target: H160) -> bool {
        if pallet_evm::AccountCodes::<Runtime>::decode_len(target).unwrap_or(0) > 0 {
            return true;
        }
        matches!(
            <<Runtime as pallet_evm::Config>::PrecompilesValue as Get<
                <Runtime as pallet_evm::Config>::PrecompilesType,
            >>::get()
            .is_precompile(target, 0),
            pallet_evm::IsPrecompileResult::Answer {
                is_precompile: true,
                ..
            }
        )
    }

    fn validate_evm_target_and_weight(
        target: H160,
        input: &[u8],
        gas_limit: u64,
        trigger_mode: TriggerMode,
    ) -> Result<(Weight, u64), ConditionValidationError> {
        if target == H160::zero()
            || target == staticcall_trampoline_address()
            || gas_limit == 0
            || gas_limit > pallet_shield::MAX_CONDITION_GAS_LIMIT
        {
            return Err(ConditionValidationError::InvalidCondition);
        }
        if trigger_mode == TriggerMode::AutoPoll && !Self::is_evm_callable(target) {
            return Err(ConditionValidationError::InvalidCondition);
        }
        Ok((Self::evm_eval_weight(target, input, gas_limit), gas_limit))
    }

    fn decode_abi_bool(bytes: &[u8]) -> ConditionEvalOutcome {
        if bytes.len() != 32 {
            return ConditionEvalOutcome::Error;
        }
        let Some((last, prefix)) = bytes.split_last() else {
            return ConditionEvalOutcome::Error;
        };
        if !prefix.iter().all(|&b| b == 0) {
            return ConditionEvalOutcome::Error;
        }
        match *last {
            0 => ConditionEvalOutcome::False,
            1 => ConditionEvalOutcome::True,
            _ => ConditionEvalOutcome::Error,
        }
    }

    fn evaluate_evm_static_call(
        target: H160,
        input: &[u8],
        gas_limit: u64,
    ) -> (ConditionEvalOutcome, Weight) {
        let trampoline = staticcall_trampoline_address();
        if target == H160::zero()
            || target == trampoline
            || gas_limit == 0
            || gas_limit > pallet_shield::MAX_CONDITION_GAS_LIMIT
        {
            return (
                ConditionEvalOutcome::Error,
                Weight::from_parts(pallet_shield::CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME, 0),
            );
        }

        let outer_gas = Self::outer_trampoline_gas(target, input, gas_limit);
        let weight_limit = Self::evm_eval_weight(target, input, gas_limit);

        let mut trampoline_input = Vec::with_capacity(32usize.saturating_add(input.len()));
        trampoline_input.extend_from_slice(&[0u8; 12]);
        trampoline_input.extend_from_slice(target.as_bytes());
        trampoline_input.extend_from_slice(input);

        // Execute strictly inside a rolled-back storage transaction with the transient
        // `STATICCALL` trampoline installed so:
        // 1. EVM `STATICCALL` enforces read-only semantics inside the VM and across all
        //    Subtensor precompiles (`handle.is_static()`).
        // 2. `TransactionOutcome::Rollback` guarantees zero persistent storage mutations,
        //    zero emitted events, and automatic cleanup of the trampoline bytecode.
        let eval_res: Result<(ConditionEvalOutcome, Weight), DispatchError> =
            with_transaction(|| {
                pallet_evm::AccountCodes::<Runtime>::insert(
                    trampoline,
                    STATICCALL_TRAMPOLINE_CODE.to_vec(),
                );
                let call_result = <Runtime as pallet_evm::Config>::Runner::call(
                    H160::zero(),
                    trampoline,
                    trampoline_input,
                    U256::zero(),
                    outer_gas,
                    None,
                    None,
                    None,
                    Vec::new(),
                    Vec::new(),
                    false,
                    false,
                    Some(weight_limit),
                    Some(0),
                    <Runtime as pallet_evm::Config>::config(),
                );
                let result = match call_result {
                    Ok(exec_info) => {
                        let used_gas: u64 = exec_info
                            .used_gas
                            .effective
                            .max(exec_info.used_gas.standard)
                            .unique_saturated_into();
                        let mapped_actual =
                            <Runtime as pallet_evm::Config>::GasWeightMapping::gas_to_weight(
                                used_gas, true,
                            );
                        let actual_weight = Weight::from_parts(
                            mapped_actual
                                .ref_time()
                                .saturating_add(
                                    pallet_shield::CONDITIONAL_EVM_BASE_OVERHEAD_REF_TIME,
                                )
                                .min(weight_limit.ref_time()),
                            mapped_actual.proof_size().min(weight_limit.proof_size()),
                        );
                        let outcome = if matches!(exec_info.exit_reason, ExitReason::Succeed(_)) {
                            Self::decode_abi_bool(exec_info.value.as_slice())
                        } else {
                            ConditionEvalOutcome::Error
                        };
                        (outcome, actual_weight)
                    }
                    Err(_) => (ConditionEvalOutcome::Error, weight_limit),
                };
                TransactionOutcome::Rollback(Ok(result))
            });

        eval_res.unwrap_or((ConditionEvalOutcome::Error, weight_limit))
    }

    fn evaluate_leaf(leaf: &ConditionalLeaf, now: u64) -> (ConditionEvalOutcome, Weight) {
        match leaf {
            ConditionalLeaf::AtBlock { block } => {
                let outcome = if now >= *block {
                    ConditionEvalOutcome::True
                } else {
                    ConditionEvalOutcome::False
                };
                (outcome, leaf.estimated_eval_weight())
            }
            ConditionalLeaf::StorageCompare { key, op } => (
                pallet_shield::conditional::evaluate_storage_compare(key.as_slice(), op),
                leaf.estimated_eval_weight(),
            ),
            ConditionalLeaf::EvmStaticCall {
                target,
                input,
                gas_limit,
            } => Self::evaluate_evm_static_call(*target, input.as_slice(), *gas_limit),
        }
    }
}

impl ConditionEvaluator<<Runtime as frame_system::Config>::AccountId>
    for RuntimeConditionEvaluator
{
    fn validate_and_weight(
        _submitter: Option<&<Runtime as frame_system::Config>::AccountId>,
        condition: &ConditionalIbeCondition,
        trigger_mode: TriggerMode,
        _now: u64,
    ) -> Result<Weight, ConditionValidationError> {
        match condition {
            ConditionalIbeCondition::AtBlock { .. } => Ok(condition.estimated_eval_weight()),
            ConditionalIbeCondition::StorageCompare { key, .. } => {
                if !pallet_shield::conditional::is_authorized_storage_key(key.as_slice()) {
                    return Err(ConditionValidationError::InvalidCondition);
                }
                Ok(condition.estimated_eval_weight())
            }
            ConditionalIbeCondition::EvmStaticCall {
                target,
                input,
                gas_limit,
            } => Self::validate_evm_target_and_weight(
                *target,
                input.as_slice(),
                *gas_limit,
                trigger_mode,
            )
            .map(|(w, _)| w),
            ConditionalIbeCondition::Combinator { op, leaves } => {
                if leaves.is_empty() {
                    return Err(ConditionValidationError::InvalidCondition);
                }
                if *op == pallet_shield::CombinatorOp::Not && leaves.len() != 1 {
                    return Err(ConditionValidationError::InvalidCondition);
                }
                let mut total_weight =
                    Weight::from_parts(pallet_shield::CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME, 0);
                let mut total_gas = 0u64;
                for leaf in leaves.iter() {
                    let (leaf_weight, leaf_gas) = match leaf {
                        ConditionalLeaf::AtBlock { .. } => (leaf.estimated_eval_weight(), 0u64),
                        ConditionalLeaf::StorageCompare { key, .. } => {
                            if !pallet_shield::conditional::is_authorized_storage_key(
                                key.as_slice(),
                            ) {
                                return Err(ConditionValidationError::InvalidCondition);
                            }
                            (leaf.estimated_eval_weight(), 0u64)
                        }
                        ConditionalLeaf::EvmStaticCall {
                            target,
                            input,
                            gas_limit,
                        } => Self::validate_evm_target_and_weight(
                            *target,
                            input.as_slice(),
                            *gas_limit,
                            trigger_mode,
                        )?,
                    };
                    total_weight = total_weight.saturating_add(leaf_weight);
                    total_gas = total_gas
                        .checked_add(leaf_gas)
                        .ok_or(ConditionValidationError::InvalidCondition)?;
                    if total_gas > pallet_shield::MAX_CONDITION_GAS_LIMIT {
                        return Err(ConditionValidationError::InvalidCondition);
                    }
                }
                Ok(total_weight)
            }
        }
    }

    fn evaluate(condition: &ConditionalIbeCondition, now: u64) -> (ConditionEvalOutcome, Weight) {
        match condition {
            ConditionalIbeCondition::AtBlock { block } => {
                let outcome = if now >= *block {
                    ConditionEvalOutcome::True
                } else {
                    ConditionEvalOutcome::False
                };
                (outcome, condition.estimated_eval_weight())
            }
            ConditionalIbeCondition::StorageCompare { key, op } => (
                pallet_shield::conditional::evaluate_storage_compare(key.as_slice(), op),
                condition.estimated_eval_weight(),
            ),
            ConditionalIbeCondition::EvmStaticCall {
                target,
                input,
                gas_limit,
            } => Self::evaluate_evm_static_call(*target, input.as_slice(), *gas_limit),
            ConditionalIbeCondition::Combinator { op, leaves } => {
                pallet_shield::conditional::evaluate_combinator(*op, leaves.as_slice(), |leaf| {
                    Self::evaluate_leaf(leaf, now)
                })
            }
        }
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
                identity_kind: IbeIdentityKind::Block,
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

    #[test]
    fn runtime_evm_staticcall_evaluates_true_false_rejects_sstore_and_reads_subtensor_precompile() {
        use frame_support::BoundedVec;
        use pallet_shield::{ConditionEvalOutcome, ConditionEvaluator, ConditionValidationError};
        use subtensor_runtime_common::NetUid;

        let mut ext = sp_io::TestExternalities::new_empty();
        ext.execute_with(|| {
            let addr_true = H160::from_low_u64_be(0x10001);
            let addr_false = H160::from_low_u64_be(0x10002);
            let addr_sstore = H160::from_low_u64_be(0x10003);
            let addr_bad_bool = H160::from_low_u64_be(0x10004);

            // PUSH1 1, PUSH1 0, MSTORE, PUSH1 32, PUSH1 0, RETURN
            pallet_evm::AccountCodes::<Runtime>::insert(
                addr_true,
                vec![0x60, 0x01, 0x60, 0x00, 0x52, 0x60, 0x20, 0x60, 0x00, 0xF3],
            );
            // PUSH1 0, PUSH1 0, MSTORE, PUSH1 32, PUSH1 0, RETURN
            pallet_evm::AccountCodes::<Runtime>::insert(
                addr_false,
                vec![0x60, 0x00, 0x60, 0x00, 0x52, 0x60, 0x20, 0x60, 0x00, 0xF3],
            );
            // PUSH1 0x42, PUSH1 0x00, SSTORE, PUSH1 1, PUSH1 0, MSTORE, PUSH1 32, PUSH1 0, RETURN
            pallet_evm::AccountCodes::<Runtime>::insert(
                addr_sstore,
                vec![
                    0x60, 0x42, 0x60, 0x00, 0x55, 0x60, 0x01, 0x60, 0x00, 0x52, 0x60, 0x20, 0x60,
                    0x00, 0xF3,
                ],
            );
            // PUSH1 2, PUSH1 0, MSTORE, PUSH1 32, PUSH1 0, RETURN (invalid ABI bool!)
            pallet_evm::AccountCodes::<Runtime>::insert(
                addr_bad_bool,
                vec![0x60, 0x02, 0x60, 0x00, 0x52, 0x60, 0x20, 0x60, 0x00, 0xF3],
            );

            let mk_call = |target: H160, input: Vec<u8>| ConditionalIbeCondition::EvmStaticCall {
                target,
                input: BoundedVec::truncate_from(input),
                gas_limit: 50_000,
            };

            assert!(
                RuntimeConditionEvaluator::validate_and_weight(
                    None,
                    &mk_call(addr_true, vec![]),
                    TriggerMode::AutoPoll,
                    1,
                )
                .is_ok()
            );
            // AutoPoll rejects non-existent EOA and sentinel trampoline address.
            assert_eq!(
                RuntimeConditionEvaluator::validate_and_weight(
                    None,
                    &mk_call(H160::from_low_u64_be(0x99999), vec![]),
                    TriggerMode::AutoPoll,
                    1,
                ),
                Err(ConditionValidationError::InvalidCondition)
            );
            assert_eq!(
                RuntimeConditionEvaluator::validate_and_weight(
                    None,
                    &mk_call(staticcall_trampoline_address(), vec![]),
                    TriggerMode::KeeperTriggered { keeper_bounty: 0 },
                    1,
                ),
                Err(ConditionValidationError::InvalidCondition)
            );

            // Pure view true/false contracts.
            assert_eq!(
                RuntimeConditionEvaluator::evaluate(&mk_call(addr_true, vec![]), 1).0,
                ConditionEvalOutcome::True
            );
            assert_eq!(
                RuntimeConditionEvaluator::evaluate(&mk_call(addr_false, vec![]), 1).0,
                ConditionEvalOutcome::False
            );

            // Malicious SSTORE fails inside STATICCALL AND leaves zero persistent state!
            assert_eq!(
                RuntimeConditionEvaluator::evaluate(&mk_call(addr_sstore, vec![]), 1).0,
                ConditionEvalOutcome::Error
            );
            assert_eq!(
                pallet_evm::AccountStorages::<Runtime>::get(addr_sstore, H256::zero()),
                H256::zero()
            );
            assert!(
                pallet_evm::AccountCodes::<Runtime>::get(staticcall_trampoline_address())
                    .is_empty()
            );

            // Invalid ABI bool (2 instead of 0/1) returns Error.
            assert_eq!(
                RuntimeConditionEvaluator::evaluate(&mk_call(addr_bad_bool, vec![]), 1).0,
                ConditionEvalOutcome::Error
            );

            // Direct read-only call to Subtensor `SubnetPrecompile` (`0x0803`):
            // `getLiquidAlphaEnabled(uint16)` returns live Substrate pallet state!
            let subnet_precompile = H160::from_low_u64_be(2051);
            let mut input =
                sp_io::hashing::keccak_256(b"getLiquidAlphaEnabled(uint16)")[..4].to_vec();
            let mut arg = [0u8; 32];
            arg[31] = 1; // netuid = 1
            input.extend_from_slice(&arg);

            let precompile_cond = mk_call(subnet_precompile, input);
            assert!(
                RuntimeConditionEvaluator::validate_and_weight(
                    None,
                    &precompile_cond,
                    TriggerMode::AutoPoll,
                    1,
                )
                .is_ok()
            );
            assert_eq!(
                RuntimeConditionEvaluator::evaluate(&precompile_cond, 1).0,
                ConditionEvalOutcome::False
            );
            pallet_subtensor::LiquidAlphaOn::<Runtime>::insert(NetUid::from(1u16), true);
            assert_eq!(
                RuntimeConditionEvaluator::evaluate(&precompile_cond, 1).0,
                ConditionEvalOutcome::True
            );

            // Mutating precompile (`registerNetwork(bytes32)`) must fail under STATICCALL.
            let mut mutating_input =
                sp_io::hashing::keccak_256(b"registerNetwork(bytes32)")[..4].to_vec();
            mutating_input.extend_from_slice(&[0xAAu8; 32]);
            assert_eq!(
                RuntimeConditionEvaluator::evaluate(
                    &mk_call(subnet_precompile, mutating_input),
                    1,
                )
                .0,
                ConditionEvalOutcome::Error
            );
        });
    }

    #[test]
    fn runtime_generic_conditional_evm_shared_identity_end_to_end_executive() {
        use ark_serialize::CanonicalSerialize;
        use core::ops::Mul;
        use frame_support::{BoundedVec, traits::Currency};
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
            let genesis_hash = H256::repeat_byte(0x19);
            frame_system::BlockHash::<Runtime>::insert(0u32, genesis_hash);
            pallet_aura::Authorities::<Runtime>::put(
                BoundedVec::try_from(vec![sp_consensus_aura::sr25519::AuthorityId::from(
                    sp_core::sr25519::Public::from_raw([1u8; 32]),
                )])
                .unwrap(),
            );

            let pair_a = sp_core::sr25519::Pair::from_seed(&[0x51u8; 32]);
            let pair_b = sp_core::sr25519::Pair::from_seed(&[0x52u8; 32]);
            let pair_keeper = sp_core::sr25519::Pair::from_seed(&[0x53u8; 32]);
            let sender_a = AccountId::from(pair_a.public().0);
            let sender_b = AccountId::from(pair_b.public().0);
            let keeper = AccountId::from(pair_keeper.public().0);
            for acc in [&sender_a, &sender_b, &keeper] {
                let _ = crate::Balances::deposit_creating(acc, TaoBalance::new(100_000_000_000));
            }

            // Deploy a 15-byte EVM oracle predicate: returns `bool(SLOAD(0) >= 100)`.
            // PUSH1 100, PUSH1 0, SLOAD, LT, ISZERO, PUSH1 0, MSTORE, PUSH1 32, PUSH1 0, RETURN
            let oracle_addr = H160::from_low_u64_be(0x20001);
            pallet_evm::AccountCodes::<Runtime>::insert(
                oracle_addr,
                vec![
                    0x60, 0x64, 0x60, 0x00, 0x54, 0x10, 0x15, 0x60, 0x00, 0x52, 0x60, 0x20, 0x60,
                    0x00, 0xF3,
                ],
            );
            let mut low_val = [0u8; 32];
            low_val[31] = 50;
            pallet_evm::AccountStorages::<Runtime>::insert(
                oracle_addr,
                H256::zero(),
                H256::from(low_val),
            );

            // Real BLS12-381 keypair + Epoch 0 key.
            let sk = <TinyBLS381 as EngineBLS>::Scalar::from(77u64);
            let mpk = <IbeRuntimePublicShare as Group>::generator().mul(sk);
            let mut mpk_bytes = alloc::vec::Vec::new();
            mpk.serialize_compressed(&mut mpk_bytes).unwrap();
            let key_id = [0x33u8; 16];
            pallet_shield::IbeEpochKeys::<Runtime>::insert(
                0u64,
                IbeEpochPublicKey {
                    epoch: 0,
                    key_id,
                    master_public_key: BoundedMasterPublicKey::try_from(mpk_bytes).unwrap(),
                    total_weight: 1,
                    threshold_weight: 1,
                    public_atoms: BoundedDkgPublicShareAtoms::default(),
                    first_block: 0,
                    last_block: 100,
                },
            );

            // Block 1: both Sender A (AutoPoll) and Sender B (KeeperTriggered) submit under
            // the SAME generic EvmStaticCall condition and `not_before_block = 3`.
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

            let condition = ConditionalIbeCondition::EvmStaticCall {
                target: oracle_addr,
                input: Default::default(),
                gas_limit: 50_000,
            };
            let cond_hash = condition.condition_hash();
            let not_before_block = 3u64;
            let identity_kind = IbeIdentityKind::Conditional {
                condition_hash: cond_hash,
                not_before_block,
            };
            let id_bytes = identity_bytes(genesis_hash, 0, not_before_block, key_id, identity_kind);
            let identity = Identity::new(identity_domain(identity_kind), vec![id_bytes]);
            let mut rng = ChaCha20Rng::from_seed([0x88u8; 32]);

            let make_cond_envelope =
                |pair: &sp_core::sr25519::Pair, tag: &[u8], rng: &mut ChaCha20Rng| {
                    let inner_xt = real_signed_extrinsic(
                        pair,
                        0,
                        RuntimeCall::System(SystemCall::remark {
                            remark: tag.to_vec(),
                        }),
                    );
                    let plaintext = inner_xt.encode();
                    let ct = tle::<TinyBLS381, AESGCMStreamCipherProvider, _>(
                        mpk,
                        [0x77u8; 32],
                        &plaintext,
                        identity.clone(),
                        rng,
                    )
                    .expect("conditional IBE encrypt succeeds");
                    let mut ct_bytes = alloc::vec::Vec::new();
                    ct.serialize_compressed(&mut ct_bytes).unwrap();
                    let env = IbeEncryptedExtrinsicV1 {
                        magic: stp_mev_shield_ibe::MEV_SHIELD_IBE_MAGIC,
                        version: MEV_SHIELD_IBE_VERSION,
                        epoch: 0,
                        target_block: not_before_block,
                        key_id,
                        commitment: stp_mev_shield_ibe::plaintext_commitment(&plaintext),
                        ciphertext: ct_bytes,
                    };
                    BoundedVec::<u8, pallet_shield::MaxEncryptedCallSize>::try_from(env.encode())
                        .unwrap()
                };

            let env_a = make_cond_envelope(&pair_a, b"cond-a", &mut rng);
            let env_b = make_cond_envelope(&pair_b, b"cond-b", &mut rng);

            assert_eq!(
                pallet_shield::Pallet::<Runtime>::submit_conditional_encrypted(
                    crate::RuntimeOrigin::signed(sender_a.clone()),
                    env_a,
                    condition.clone(),
                    20,
                ),
                Ok(())
            );
            assert_eq!(
                pallet_shield::Pallet::<Runtime>::submit_conditional_encrypted_with_mode(
                    crate::RuntimeOrigin::signed(sender_b.clone()),
                    env_b,
                    condition,
                    20,
                    TriggerMode::KeeperTriggered { keeper_bounty: 500 },
                ),
                Ok(())
            );
            let block_1_hash = crate::Executive::finalize_block().hash();

            // Block 2 (`now = 2 < not_before = 3`): neither entry fires.
            let mut digest_2 = Digest::default();
            digest_2.push(DigestItem::PreRuntime(
                sp_consensus_aura::AURA_ENGINE_ID,
                sp_consensus_aura::Slot::from(2u64).encode(),
            ));
            let header_2 =
                crate::Header::new(2, H256::zero(), H256::zero(), block_1_hash, digest_2);
            crate::Executive::initialize_block(&header_2);
            let ts_2 =
                UncheckedExtrinsic::new_bare(RuntimeCall::Timestamp(pallet_timestamp::Call::set {
                    now: 24_000,
                }));
            assert_eq!(crate::Executive::apply_extrinsic(ts_2), Ok(Ok(())));
            assert!(pallet_shield::Pallet::<Runtime>::pending_ibe_identities(16).is_empty());

            // Oracle price crosses 150 (>= 100) before block 3!
            let mut high_val = [0u8; 32];
            high_val[31] = 150;
            pallet_evm::AccountStorages::<Runtime>::insert(
                oracle_addr,
                H256::zero(),
                H256::from(high_val),
            );
            let block_2_hash = crate::Executive::finalize_block().hash();

            // Block 3: AutoPoll entry #0 fires in `on_initialize`; Keeper triggers #1 in body!
            let mut digest_3 = Digest::default();
            digest_3.push(DigestItem::PreRuntime(
                sp_consensus_aura::AURA_ENGINE_ID,
                sp_consensus_aura::Slot::from(3u64).encode(),
            ));
            let header_3 =
                crate::Header::new(3, H256::zero(), H256::zero(), block_2_hash, digest_3);
            crate::Executive::initialize_block(&header_3);
            assert!(!pallet_shield::Pallet::<Runtime>::has_fired_conditional_ibe());
            let ts_3 =
                UncheckedExtrinsic::new_bare(RuntimeCall::Timestamp(pallet_timestamp::Call::set {
                    now: 36_000,
                }));
            assert_eq!(crate::Executive::apply_extrinsic(ts_3), Ok(Ok(())));

            let keeper_before = crate::Balances::free_balance(&keeper);
            assert_eq!(
                pallet_shield::Pallet::<Runtime>::trigger_conditional(
                    crate::RuntimeOrigin::signed(keeper.clone()),
                    1,
                ),
                Ok(())
            );
            assert_eq!(
                crate::Balances::free_balance(&keeper),
                keeper_before + TaoBalance::new(500)
            );

            // Both entries collapse into ONE shared conditional identity for `target_block = 4`!
            let pending_ids = pallet_shield::Pallet::<Runtime>::pending_ibe_identities(16);
            assert_eq!(pending_ids.len(), 1);
            assert_eq!(pending_ids[0].target_block, 4);
            assert_eq!(pending_ids[0].identity_kind, identity_kind);
            let block_3_hash = crate::Executive::finalize_block().hash();

            // Block 4: Inject ONE combined BLS12-381 conditional key in pre-runtime digest ->
            // decrypts and executes BOTH Sender A and Sender B atomically in `on_initialize`!
            let q_id = identity.public::<TinyBLS381>();
            let sk_id = q_id.mul(sk);
            let mut sk_id_bytes = alloc::vec::Vec::new();
            sk_id.serialize_compressed(&mut sk_id_bytes).unwrap();
            let cond_key = IbeBlockDecryptionKeyV1 {
                version: MEV_SHIELD_IBE_VERSION,
                epoch: 0,
                target_block: 4,
                key_id,
                identity_kind,
                finalized_ordering_block_number: 3,
                finalized_ordering_block_hash: block_3_hash,
                identity_decryption_key: sk_id_bytes.try_into().unwrap(),
            };
            let digest_payload = IbeBlockDecryptionKeyPreRuntimeDigestData {
                keys: BoundedIbeBlockDecryptionKeys::try_from(vec![cond_key]).unwrap(),
            }
            .encode();
            let mut digest_4 = Digest::default();
            digest_4.push(DigestItem::PreRuntime(
                sp_consensus_aura::AURA_ENGINE_ID,
                sp_consensus_aura::Slot::from(4u64).encode(),
            ));
            digest_4.push(DigestItem::PreRuntime(
                IBE_BLOCK_DECRYPTION_KEYS_ENGINE_ID,
                digest_payload,
            ));
            let header_4 =
                crate::Header::new(4, H256::zero(), H256::zero(), block_3_hash, digest_4);
            crate::Executive::initialize_block(&header_4);

            // BOTH decrypted inner extrinsics executed atomically!
            assert_eq!(frame_system::Pallet::<Runtime>::account_nonce(&sender_a), 1);
            assert_eq!(frame_system::Pallet::<Runtime>::account_nonce(&sender_b), 1);
            assert_eq!(
                pallet_shield::PendingConditionalIbeQueue::<Runtime>::count(),
                0
            );
            assert!(
                pallet_shield::ReleasedConditionKeys::<Runtime>::contains_key((
                    0,
                    key_id,
                    not_before_block,
                    cond_hash,
                ))
            );
            assert_eq!(frame_system::Pallet::<Runtime>::extrinsic_index(), Some(0));

            // Timestamp inherent & extrinsics_root remain intact!
            let ts_4 =
                UncheckedExtrinsic::new_bare(RuntimeCall::Timestamp(pallet_timestamp::Call::set {
                    now: 48_000,
                }));
            assert_eq!(crate::Executive::apply_extrinsic(ts_4.clone()), Ok(Ok(())));
            let finalized_header_4 = crate::Executive::finalize_block();
            let expected_extrinsics_root =
                BlakeTwo256::ordered_trie_root(vec![ts_4.encode()], StateVersion::V1);
            assert_eq!(
                *finalized_header_4.extrinsics_root(),
                expected_extrinsics_root
            );
        });
    }
}
