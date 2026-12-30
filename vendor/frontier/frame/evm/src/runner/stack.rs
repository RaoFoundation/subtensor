// This file is part of Frontier.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// 	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! EVM stack-based runner.

use alloc::{
	boxed::Box,
	collections::{btree_map::BTreeMap, btree_set::BTreeSet},
	vec::Vec,
};
use core::{cell::OnceCell, marker::PhantomData, mem};
use ethereum::AuthorizationList;
use evm::{
	backend::Backend as BackendT,
	executor::stack::{Accessed, StackExecutor, StackState as StackStateT, StackSubstateMetadata},
	gasometer::{GasCost, StorageTarget},
	ExitError, ExitReason, ExternalOperation, Opcode, Transfer,
};
// Cumulus
use cumulus_primitives_storage_weight_reclaim::get_proof_size;
// Substrate
use frame_support::{
	traits::{
		tokens::{
			currency::Currency, fungible::Inspect, ExistenceRequirement, Fortitude, Preservation,
		},
		Get, Time,
	},
	weights::Weight,
};
use sp_core::{H160, H256, U256};
use sp_runtime::traits::UniqueSaturatedInto;
// Frontier
use fp_evm::{
	AccessedStorage, CallInfo, CreateInfo, ExecutionInfoV2, IsPrecompileResult, Log, PrecompileSet,
	Vicinity, WeightInfo, ACCOUNT_BASIC_PROOF_SIZE, ACCOUNT_CODES_KEY_SIZE,
	ACCOUNT_CODES_METADATA_PROOF_SIZE, ACCOUNT_STORAGE_PROOF_SIZE, IS_EMPTY_CHECK_PROOF_SIZE,
	WRITE_PROOF_SIZE,
};

use super::meter::StorageMeter;
use crate::{
	runner::Runner as RunnerT, AccountCodes, AccountCodesMetadata, AccountProvider,
	AccountStorages, AddressMapping, BalanceConverter, BalanceOf, BlockHashMapping, Config,
	EnsureCreateOrigin, Error, Event, EvmBalance, FeeCalculator, GasWeightMapping,
	OnChargeEVMTransaction, OnCreate, Pallet, RunnerError,
};

#[cfg(feature = "forbid-evm-reentrancy")]
environmental::environmental!(IN_EVM: bool);

#[derive(Default)]
pub struct Runner<T: Config> {
	_marker: PhantomData<T>,
}

impl<T: Config> Runner<T>
where
	BalanceOf<T>: TryFrom<U256> + Into<U256>,
{
	fn out_of_gas<R: Default>(gas_limit: u64) -> ExecutionInfoV2<R> {
		ExecutionInfoV2 {
			value: R::default(),
			exit_reason: ExitError::OutOfGas.into(),
			used_gas: fp_evm::UsedGas {
				standard: gas_limit.into(),
				effective: gas_limit.into(),
			},
			weight_info: None,
			logs: Vec::new(),
		}
	}

	/// Bound before recovery and reuse these recovered authorities for both
	/// policy validation and EVM execution. Never recover a second time in an adapter.
	pub fn recover_authorizations(
		list: &AuthorizationList,
	) -> Result<Vec<(U256, H160, U256, Option<H160>)>, RunnerError<Error<T>>> {
		Self::check_authorization_size(list.len())?;
		let mut weight = Weight::zero();
		let mut recovered = Vec::with_capacity(list.len());
		for item in list {
			// Recovery already belongs to EIP-7702 intrinsic gas. Preserve that
			// accounting when a rejected authority returns before execution.
			weight = weight.saturating_add(T::GasWeightMapping::gas_to_weight(
				T::config().gas_auth_base_cost,
				false,
			));
			let authority = item.authorizing_address().ok();
			if let Some(authority) = authority {
				weight = weight.saturating_add(T::AddressMapping::authority_check_weight());
				if !T::AddressMapping::is_ethereum_delegation_allowed(authority) {
					return Err(RunnerError {
						error: Error::<T>::Undefined,
						weight,
					});
				}
			}
			recovered.push((item.chain_id.into(), item.address, item.nonce, authority));
		}
		Ok(recovered)
	}

	pub fn check_authorization_size(len: usize) -> Result<(), RunnerError<Error<T>>> {
		if len > fp_evm::MAX_AUTHORIZATION_LIST_SIZE {
			return Err(RunnerError {
				error: Error::<T>::AuthorizationListTooLarge,
				weight: Weight::zero(),
			});
		}
		Ok(())
	}

	#[allow(clippy::let_and_return)]
	/// Execute an already validated EVM operation.
	fn execute<'config, 'precompiles, F, R>(
		source: H160,
		value: U256,
		gas_limit: u64,
		max_fee_per_gas: Option<U256>,
		max_priority_fee_per_gas: Option<U256>,
		config: &'config evm::Config,
		precompiles: &'precompiles T::PrecompilesType,
		is_transactional: bool,
		weight_limit: Option<Weight>,
		proof_size_base_cost: Option<u64>,
		measured_proof_size_before: u64,
		account_weight: Weight,
		f: F,
	) -> Result<ExecutionInfoV2<R>, RunnerError<Error<T>>>
	where
		F: FnOnce(
			&mut StackExecutor<
				'config,
				'precompiles,
				SubstrateStackState<'_, 'config, T>,
				T::PrecompilesType,
			>,
		) -> (ExitReason, R),
		R: Default,
	{
		let (base_fee, weight) = T::FeeCalculator::min_gas_price();

		#[cfg(not(feature = "forbid-evm-reentrancy"))]
		let res = Self::execute_inner(
			source,
			value,
			gas_limit,
			max_fee_per_gas,
			max_priority_fee_per_gas,
			config,
			precompiles,
			is_transactional,
			f,
			base_fee,
			weight,
			weight_limit,
			proof_size_base_cost,
			measured_proof_size_before,
			account_weight,
		);

		#[cfg(feature = "forbid-evm-reentrancy")]
		let res = IN_EVM::using_once(&mut false, || {
			IN_EVM::with(|in_evm| {
				if *in_evm {
					return Err(RunnerError {
						error: Error::<T>::Reentrancy,
						weight,
					});
				}
				*in_evm = true;
				Ok(())
			})
			// This should always return `Some`, but let's play it safe.
			.unwrap_or(Ok(()))?;

			// Ensure that we always release the lock whenever we finish processing
			sp_core::defer! {
				IN_EVM::with(|in_evm| {
					*in_evm = false;
				});
			}

			Self::execute_inner(
				source,
				value,
				gas_limit,
				max_fee_per_gas,
				max_priority_fee_per_gas,
				config,
				precompiles,
				is_transactional,
				f,
				base_fee,
				weight,
				weight_limit,
				proof_size_base_cost,
				measured_proof_size_before,
				account_weight,
			)
		});

		res
	}

	// Execute an already validated EVM operation.
	fn execute_inner<'config, 'precompiles, F, R>(
		source: H160,
		value: U256,
		mut gas_limit: u64,
		max_fee_per_gas: Option<U256>,
		_max_priority_fee_per_gas: Option<U256>,
		config: &'config evm::Config,
		precompiles: &'precompiles T::PrecompilesType,
		is_transactional: bool,
		f: F,
		base_fee: U256,
		weight: Weight,
		weight_limit: Option<Weight>,
		proof_size_base_cost: Option<u64>,
		measured_proof_size_before: u64,
		account_weight: Weight,
	) -> Result<ExecutionInfoV2<R>, RunnerError<Error<T>>>
	where
		F: FnOnce(
			&mut StackExecutor<
				'config,
				'precompiles,
				SubstrateStackState<'_, 'config, T>,
				T::PrecompilesType,
			>,
		) -> (ExitReason, R),
		R: Default,
	{
		let weight = weight.saturating_add(account_weight);
		// Used to record the external costs in the evm through the StackState implementation
		// Keep external ref-time accounting even on chains without a PoV gas
		// ratio. Gas refunds must not erase the cost of registry work performed.
		let weight_limit = crate::account_cost::external_weight_limit::<T>(gas_limit, weight_limit);
		let mut maybe_weight_info =
			WeightInfo::new_from_weight_limit(weight_limit, proof_size_base_cost).map_err(
				|_| RunnerError {
					error: Error::<T>::GasLimitTooLow,
					weight,
				},
			)?;
		if let Some(info) = maybe_weight_info.as_mut() {
			info.try_record_ref_time_or_fail(account_weight.ref_time())
				.and_then(|_| info.try_record_proof_size_or_fail(account_weight.proof_size()))
				.map_err(|_| RunnerError {
					error: Error::<T>::GasLimitTooLow,
					weight: account_weight,
				})?;
		}

		// The precompile check is only used for transactional invocations. However, here we always
		// execute the check, because the check has side effects.
		match precompiles.is_precompile(source, gas_limit) {
			IsPrecompileResult::Answer { extra_cost, .. } => {
				gas_limit = gas_limit.saturating_sub(extra_cost);
			}
			IsPrecompileResult::OutOfGas => {
				return Ok(ExecutionInfoV2 {
					exit_reason: ExitError::OutOfGas.into(),
					value: Default::default(),
					used_gas: fp_evm::UsedGas {
						standard: gas_limit.into(),
						effective: gas_limit.into(),
					},
					weight_info: maybe_weight_info,
					logs: Default::default(),
				})
			}
		};

		// Only check the restrictions of EIP-3607 if the source of the EVM operation is from an external transaction.
		// If the source of this EVM operation is from an internal call, like from `eth_call` or `eth_estimateGas` RPC,
		// we will skip the checks for the EIP-3607.
		//
		// EIP-3607: https://eips.ethereum.org/EIPS/eip-3607
		// Do not allow transactions for which `tx.sender` has any code deployed,
		// unless the runtime explicitly authorizes contract-origin execution
		// (e.g. a governance-recovered PQ-bound contract wallet).
		if is_transactional && Pallet::<T>::is_contract_sender(source) {
			return Err(RunnerError {
				error: Error::<T>::TransactionMustComeFromEOA,
				weight,
			});
		}

		// TODO: remove this once we have a proper way to set the max_priority_fee_per_gas
		let max_priority_fee_per_gas = None;

		let total_fee_per_gas = if is_transactional {
			match (max_fee_per_gas, max_priority_fee_per_gas) {
				// Zero max_fee_per_gas for validated transactional calls exist in XCM -> EVM
				// because fees are already withdrawn in the xcm-executor.
				(Some(max_fee), _) if max_fee.is_zero() => U256::zero(),
				// With no tip, we pay exactly the base_fee
				(Some(_), None) => base_fee,
				// With tip, we include as much of the tip on top of base_fee that we can, never
				// exceeding max_fee_per_gas
				(Some(max_fee_per_gas), Some(max_priority_fee_per_gas)) => {
					let actual_priority_fee_per_gas = max_fee_per_gas
						.saturating_sub(base_fee)
						.min(max_priority_fee_per_gas);

					base_fee.saturating_add(actual_priority_fee_per_gas)
				}
				_ => {
					return Err(RunnerError {
						error: Error::<T>::GasPriceTooLow,
						weight,
					})
				}
			}
		} else {
			// Gas price check is skipped for non-transactional calls or creates
			Default::default()
		};

		// After eip-1559 we make sure the account can pay both the evm execution and priority fees.
		let total_fee =
			total_fee_per_gas
				.checked_mul(U256::from(gas_limit))
				.ok_or(RunnerError {
					error: Error::<T>::FeeOverflow,
					weight,
				})?;

		// Deduct fee from the `source` account. Returns `None` if `total_fee` is Zero.
		// === Note: This fee gets converted to substrate decimals in `withdraw_fee` ===
		let fee = T::OnChargeTransaction::withdraw_fee(&source, EvmBalance::new(total_fee))
			.map_err(|e| RunnerError { error: e, weight })?;

		let vicinity = Vicinity {
			gas_price: base_fee,
			origin: source,
		};

		// Compute the storage limit based on the gas limit and the storage growth ratio.
		let storage_growth_ratio = T::GasLimitStorageGrowthRatio::get();
		let storage_limit = if storage_growth_ratio > 0 {
			let storage_limit = gas_limit.saturating_div(storage_growth_ratio);
			Some(storage_limit)
		} else {
			None
		};

		let metadata = StackSubstateMetadata::new(gas_limit, config);
		let state = SubstrateStackState::new(&vicinity, metadata, maybe_weight_info, storage_limit);
		let mut executor = StackExecutor::new_with_precompiles(state, config, precompiles);

		// Execute the EVM call.
		let (reason, retv, used_gas, effective_gas) =
			fp_evm::handle_storage_oog::<R, _>(gas_limit, || {
				let (reason, retv) = f(&mut executor);
				if fp_evm::is_storage_oog() {
					// The pinned executor can return from CREATE's nonce update
					// without exiting its frame. Unwind only this executor's frames;
					// root nonce/authorization changes and fee withdrawal must survive.
					while executor.state().substate.parent.is_some() {
						let _ = executor.state_mut().exit_discard();
					}
				}

				// Compute the storage gas cost based on the storage growth.
				let storage_gas = match &executor.state().storage_meter {
					Some(storage_meter) => storage_meter.storage_to_gas(storage_growth_ratio),
					None => 0,
				};

				let estimated_proof_size = executor
					.state()
					.weight_info()
					.unwrap_or_default()
					.proof_size_usage
					.unwrap_or_default();

				// Obtain the actual proof size usage using the ProofSizeExt host-function or fallback
				// and use the estimated proof size
				let actual_proof_size = if let Some(measured_proof_size_after) = get_proof_size() {
					// actual_proof_size = proof_size_base_cost + proof_size measured with ProofSizeExt
					let actual_proof_size =
						proof_size_base_cost.unwrap_or_default().saturating_add(
							measured_proof_size_after.saturating_sub(measured_proof_size_before),
						);

					log::trace!(
						target: "evm",
						"Proof size computation: (estimated: {}, actual: {})",
						estimated_proof_size,
						actual_proof_size
					);

					// If the proof_size calculated from the host-function gives an higher cost than
					// the estimated proof_size, we should use the estimated proof_size to compute
					// the PoV gas.
					//
					// TODO: The estimated proof_size should always be an overestimate
					if actual_proof_size > estimated_proof_size {
						log::debug!(
							target: "evm",
							"Proof size underestimation detected! (estimated: {}, actual: {}, diff: {})",
							estimated_proof_size,
							actual_proof_size,
							actual_proof_size.saturating_sub(estimated_proof_size),
						);
						estimated_proof_size
					} else {
						actual_proof_size
					}
				} else {
					estimated_proof_size
				};

				// Post execution.
				let pov_gas = actual_proof_size.saturating_mul(T::GasLimitPovSizeRatio::get());
				let used_gas = executor.used_gas();
				let external_gas = crate::account_cost::gas::<T>(Weight::from_parts(
					executor
						.state()
						.weight_info()
						.and_then(|info| info.ref_time_usage)
						.unwrap_or_default(),
					0,
				));
				let effective_gas = used_gas.max(pov_gas).max(storage_gas).max(external_gas);

				log::debug!(
					target: "evm",
					"Calculating effective gas: max(used: {}, pov: {}, storage: {}) = {}",
					used_gas,
					pov_gas,
					storage_gas,
					effective_gas
				);

				(reason, retv, used_gas, U256::from(effective_gas))
			});

		let actual_fee = effective_gas.saturating_mul(total_fee_per_gas);
		let actual_base_fee = effective_gas.saturating_mul(base_fee);

		log::debug!(
			target: "evm",
			"Execution {:?} [source: {:?}, value: {}, gas_limit: {}, actual_fee: {}, used_gas: {}, effective_gas: {}, base_fee: {}, total_fee_per_gas: {}, is_transactional: {}]",
			reason,
			source,
			value,
			gas_limit,
			actual_fee,
			used_gas,
			effective_gas,
			base_fee,
			total_fee_per_gas,
			is_transactional
		);
		// The difference between initially withdrawn and the actual cost is refunded.
		//
		// Considered the following request:
		// +-----------+---------+--------------+
		// | Gas_limit | Max_Fee | Max_Priority |
		// +-----------+---------+--------------+
		// |        20 |      10 |            6 |
		// +-----------+---------+--------------+
		//
		// And execution:
		// +----------+----------+
		// | Gas_used | Base_Fee |
		// +----------+----------+
		// |        5 |        2 |
		// +----------+----------+
		//
		// Initially withdrawn 10 * 20 = 200.
		// Actual cost (2 + 6) * 5 = 40.
		// Refunded 200 - 40 = 160.
		// Tip 5 * 6 = 30.
		// Burned 200 - (160 + 30) = 10. Which is equivalent to gas_used * base_fee.
		// === Note: we expect acutal_fee and actual_base_fee to be in EVM decimals. but `fee` should be in substrate decimals already ===
		// === Note: `actual_priority_fee` gets converted to substrate decimals in `correct_and_deposit_fee` ===
		let actual_priority_fee = T::OnChargeTransaction::correct_and_deposit_fee(
			&source,
			// Actual fee after evm execution, including tip.
			EvmBalance::new(actual_fee),
			// Base fee.
			EvmBalance::new(actual_base_fee),
			// Fee initially withdrawn.
			fee,
		);
		// === Note: `actual_priority_fee` is already in substrate decimals ===
		T::OnChargeTransaction::pay_priority_fee(actual_priority_fee);

		let state = executor.into_state();

		for address in &state.substate.deletes {
			log::debug!(
				target: "evm",
				"Deleting account at {:?}",
				address
			);
			Pallet::<T>::remove_account(address)
		}

		for log in &state.substate.logs {
			log::trace!(
				target: "evm",
				"Inserting log for {:?}, topics ({}) {:?}, data ({}): {:?}]",
				log.address,
				log.topics.len(),
				log.topics,
				log.data.len(),
				log.data
			);
			Pallet::<T>::deposit_event(Event::<T>::Log {
				log: Log {
					address: log.address,
					topics: log.topics.clone(),
					data: log.data.clone(),
				},
			});
		}

		Ok(ExecutionInfoV2 {
			value: retv,
			exit_reason: reason,
			used_gas: fp_evm::UsedGas {
				standard: used_gas.into(),
				effective: effective_gas,
			},
			weight_info: state.weight_info(),
			logs: state.substate.logs,
		})
	}
}

impl<T: Config> RunnerT<T> for Runner<T>
where
	BalanceOf<T>: TryFrom<U256> + Into<U256>,
{
	type Error = Error<T>;

	fn validate(
		source: H160,
		target: Option<H160>,
		input: Vec<u8>,
		value: U256,
		gas_limit: u64,
		max_fee_per_gas: Option<U256>,
		max_priority_fee_per_gas: Option<U256>,
		nonce: Option<U256>,
		access_list: Vec<(H160, Vec<H256>)>,
		authorization_list: Vec<(U256, H160, U256, Option<H160>)>,
		is_transactional: bool,
		weight_limit: Option<Weight>,
		proof_size_base_cost: Option<u64>,
		evm_config: &evm::Config,
	) -> Result<(), RunnerError<Self::Error>> {
		Self::check_authorization_size(authorization_list.len())?;
		let mut policy_weight = Weight::zero();
		for authority in authorization_list.iter().filter_map(|item| item.3) {
			policy_weight =
				policy_weight.saturating_add(T::AddressMapping::authority_check_weight());
			if !T::AddressMapping::is_ethereum_delegation_allowed(authority) {
				return Err(RunnerError {
					error: Error::<T>::Undefined,
					weight: policy_weight,
				});
			}
		}

		let (base_fee, mut weight) = T::FeeCalculator::min_gas_price();
		let (source_account, inner_weight) = Pallet::<T>::account_basic(&source);
		weight = weight
			.saturating_add(inner_weight)
			.saturating_add(policy_weight);

		let _ = fp_evm::CheckEvmTransaction::<Self::Error>::new(
			fp_evm::CheckEvmTransactionConfig {
				evm_config,
				block_gas_limit: T::BlockGasLimit::get(),
				base_fee,
				chain_id: T::ChainId::get(),
				is_transactional,
			},
			fp_evm::CheckEvmTransactionInput {
				chain_id: Some(T::ChainId::get()),
				to: target,
				input,
				nonce: nonce.unwrap_or(source_account.nonce),
				gas_limit: gas_limit.into(),
				gas_price: None,
				max_fee_per_gas,
				max_priority_fee_per_gas,
				value,
				access_list,
				authorization_list,
			},
			weight_limit,
			proof_size_base_cost,
		)
		.validate_in_block_for(&source_account)
		.and_then(|v| v.with_base_fee())
		.and_then(|v| v.with_balance_for(&source_account))
		.map_err(|error| RunnerError { error, weight })?;
		Ok(())
	}

	fn call(
		source: H160,
		target: H160,
		input: Vec<u8>,
		value: U256,
		gas_limit: u64,
		max_fee_per_gas: Option<U256>,
		max_priority_fee_per_gas: Option<U256>,
		nonce: Option<U256>,
		access_list: Vec<(H160, Vec<H256>)>,
		authorization_list: AuthorizationList,
		is_transactional: bool,
		validate: bool,
		weight_limit: Option<Weight>,
		proof_size_base_cost: Option<u64>,
		config: &evm::Config,
	) -> Result<CallInfo, RunnerError<Self::Error>> {
		if let Err(error) = crate::account_cost::check_budget::<T>(
			config,
			false,
			authorization_list.len(),
			gas_limit,
			weight_limit,
			proof_size_base_cost,
		) {
			// RPC gas estimation probes below intrinsic gas. Return an EVM
			// OOG result without recovering signatures, so binary search can
			// raise its lower bound rather than abort with a runtime error.
			if !is_transactional
				&& matches!(error, fp_evm::TransactionValidationError::GasLimitTooLow)
			{
				return Ok(Self::out_of_gas(gas_limit));
			}
			return Err(RunnerError {
				error: error.into(),
				weight: Weight::zero(),
			});
		}
		let measured_proof_size_before = get_proof_size().unwrap_or_default();
		let account_weight =
			crate::account_cost::transaction_weight::<T>(false, authorization_list.len());
		let recovery_weight = T::GasWeightMapping::gas_to_weight(
			config
				.gas_auth_base_cost
				.saturating_mul(authorization_list.len() as u64),
			false,
		)
		.saturating_add(crate::account_cost::weight::<T>(
			authorization_list.len() as u64
		));
		let signed_authorizations = authorization_list;
		let authorization_list = signed_authorizations
			.iter()
			.map(|item| (U256::from(item.chain_id), item.address, item.nonce, None))
			.collect::<Vec<_>>();

		if validate {
			Self::validate(
				source,
				Some(target),
				input.clone(),
				value,
				gas_limit,
				max_fee_per_gas,
				max_priority_fee_per_gas,
				nonce,
				access_list.clone(),
				authorization_list.clone(),
				is_transactional,
				weight_limit,
				proof_size_base_cost,
				config,
			)?;
		}

		// Recover once after validation, retaining the protected-authority check
		// for both validated and already-validated execution entry points.
		let authorization_list = Self::recover_authorizations(&signed_authorizations)?;
		let precompiles = T::PrecompilesValue::get();
		Self::execute(
			source,
			value,
			gas_limit,
			max_fee_per_gas,
			max_priority_fee_per_gas,
			config,
			&precompiles,
			is_transactional,
			weight_limit,
			proof_size_base_cost,
			measured_proof_size_before,
			account_weight,
			|executor| {
				executor.transact_call(
					source,
					target,
					value,
					input,
					gas_limit,
					access_list,
					authorization_list,
				)
			},
		)
		.map_err(|mut error| {
			error.weight = error.weight.saturating_add(recovery_weight);
			error
		})
	}

	fn create(
		source: H160,
		init: Vec<u8>,
		value: U256,
		gas_limit: u64,
		max_fee_per_gas: Option<U256>,
		max_priority_fee_per_gas: Option<U256>,
		nonce: Option<U256>,
		access_list: Vec<(H160, Vec<H256>)>,
		whitelist: Vec<H160>,
		disable_whitelist_check: bool,
		authorization_list: AuthorizationList,
		is_transactional: bool,
		validate: bool,
		weight_limit: Option<Weight>,
		proof_size_base_cost: Option<u64>,
		config: &evm::Config,
	) -> Result<CreateInfo, RunnerError<Self::Error>> {
		let (_, weight) = T::FeeCalculator::min_gas_price();

		T::CreateOriginFilter::check_create_origin(&source)
			.map_err(|error| RunnerError { error, weight })?;

		if let Err(error) = crate::account_cost::check_budget::<T>(
			config,
			true,
			authorization_list.len(),
			gas_limit,
			weight_limit,
			proof_size_base_cost,
		) {
			// RPC gas estimation probes below intrinsic gas. Return an EVM
			// OOG result without recovering signatures, so binary search can
			// raise its lower bound rather than abort with a runtime error.
			if !is_transactional
				&& matches!(error, fp_evm::TransactionValidationError::GasLimitTooLow)
			{
				return Ok(Self::out_of_gas(gas_limit));
			}
			return Err(RunnerError {
				error: error.into(),
				weight: Weight::zero(),
			});
		}
		let measured_proof_size_before = get_proof_size().unwrap_or_default();
		let account_weight =
			crate::account_cost::transaction_weight::<T>(true, authorization_list.len());
		let recovery_weight = T::GasWeightMapping::gas_to_weight(
			config
				.gas_auth_base_cost
				.saturating_mul(authorization_list.len() as u64),
			false,
		)
		.saturating_add(crate::account_cost::weight::<T>(
			authorization_list.len() as u64
		));
		let signed_authorizations = authorization_list;
		let authorization_list = signed_authorizations
			.iter()
			.map(|item| (U256::from(item.chain_id), item.address, item.nonce, None))
			.collect::<Vec<_>>();

		if validate {
			if !disable_whitelist_check && !whitelist.contains(&source) {
				return Err(RunnerError {
					error: Error::<T>::NotAllowed,
					weight: recovery_weight,
				});
			}

			Self::validate(
				source,
				None,
				init.clone(),
				value,
				gas_limit,
				max_fee_per_gas,
				max_priority_fee_per_gas,
				nonce,
				access_list.clone(),
				authorization_list.clone(),
				is_transactional,
				weight_limit,
				proof_size_base_cost,
				config,
			)?;
		}

		// Recover once after validation, retaining the protected-authority check
		// for both validated and already-validated execution entry points.
		let authorization_list = Self::recover_authorizations(&signed_authorizations)?;
		let precompiles = T::PrecompilesValue::get();
		Self::execute(
			source,
			value,
			gas_limit,
			max_fee_per_gas,
			max_priority_fee_per_gas,
			config,
			&precompiles,
			is_transactional,
			weight_limit,
			proof_size_base_cost,
			measured_proof_size_before,
			account_weight,
			|executor| {
				let address = executor.create_address(evm::CreateScheme::Legacy { caller: source });
				T::OnCreate::on_create(source, address);
				let (reason, _) = executor.transact_create(
					source,
					value,
					init,
					gas_limit,
					access_list,
					authorization_list,
				);
				(reason, address)
			},
		)
		.map_err(|mut error| {
			error.weight = error.weight.saturating_add(recovery_weight);
			error
		})
	}

	fn create2(
		source: H160,
		init: Vec<u8>,
		salt: H256,
		value: U256,
		gas_limit: u64,
		max_fee_per_gas: Option<U256>,
		max_priority_fee_per_gas: Option<U256>,
		nonce: Option<U256>,
		access_list: Vec<(H160, Vec<H256>)>,
		whitelist: Vec<H160>,
		disable_whitelist_check: bool,
		authorization_list: AuthorizationList,
		is_transactional: bool,
		validate: bool,
		weight_limit: Option<Weight>,
		proof_size_base_cost: Option<u64>,
		config: &evm::Config,
	) -> Result<CreateInfo, RunnerError<Self::Error>> {
		let (_, weight) = T::FeeCalculator::min_gas_price();

		T::CreateOriginFilter::check_create_origin(&source)
			.map_err(|error| RunnerError { error, weight })?;

		if let Err(error) = crate::account_cost::check_budget::<T>(
			config,
			true,
			authorization_list.len(),
			gas_limit,
			weight_limit,
			proof_size_base_cost,
		) {
			// RPC gas estimation probes below intrinsic gas. Return an EVM
			// OOG result without recovering signatures, so binary search can
			// raise its lower bound rather than abort with a runtime error.
			if !is_transactional
				&& matches!(error, fp_evm::TransactionValidationError::GasLimitTooLow)
			{
				return Ok(Self::out_of_gas(gas_limit));
			}
			return Err(RunnerError {
				error: error.into(),
				weight: Weight::zero(),
			});
		}
		let measured_proof_size_before = get_proof_size().unwrap_or_default();
		let account_weight =
			crate::account_cost::transaction_weight::<T>(true, authorization_list.len());
		let recovery_weight = T::GasWeightMapping::gas_to_weight(
			config
				.gas_auth_base_cost
				.saturating_mul(authorization_list.len() as u64),
			false,
		)
		.saturating_add(crate::account_cost::weight::<T>(
			authorization_list.len() as u64
		));
		let signed_authorizations = authorization_list;
		let authorization_list = signed_authorizations
			.iter()
			.map(|item| (U256::from(item.chain_id), item.address, item.nonce, None))
			.collect::<Vec<_>>();

		if validate {
			if !disable_whitelist_check && !whitelist.contains(&source) {
				return Err(RunnerError {
					error: Error::<T>::NotAllowed,
					weight: recovery_weight,
				});
			}

			Self::validate(
				source,
				None,
				init.clone(),
				value,
				gas_limit,
				max_fee_per_gas,
				max_priority_fee_per_gas,
				nonce,
				access_list.clone(),
				authorization_list.clone(),
				is_transactional,
				weight_limit,
				proof_size_base_cost,
				config,
			)?;
		}

		// Recover once after validation, retaining the protected-authority check
		// for both validated and already-validated execution entry points.
		let authorization_list = Self::recover_authorizations(&signed_authorizations)?;
		let precompiles = T::PrecompilesValue::get();
		let code_hash = H256::from(sp_io::hashing::keccak_256(&init));
		Self::execute(
			source,
			value,
			gas_limit,
			max_fee_per_gas,
			max_priority_fee_per_gas,
			config,
			&precompiles,
			is_transactional,
			weight_limit,
			proof_size_base_cost,
			measured_proof_size_before,
			account_weight,
			|executor| {
				let address = executor.create_address(evm::CreateScheme::Create2 {
					caller: source,
					code_hash,
					salt,
				});
				T::OnCreate::on_create(source, address);
				let (reason, _) = executor.transact_create2(
					source,
					value,
					init,
					salt,
					gas_limit,
					access_list,
					authorization_list,
				);
				(reason, address)
			},
		)
		.map_err(|mut error| {
			error.weight = error.weight.saturating_add(recovery_weight);
			error
		})
	}
}

const TRANSIENT_UNDO_CHUNK_LEN: usize = 2048;

struct SubstrateStackSubstate<'config> {
	metadata: StackSubstateMetadata<'config>,
	deletes: BTreeSet<H160>,
	creates: BTreeSet<H160>,
	logs: Vec<Log>,
	frame_id: u64,
	transient_checkpoint: usize,
	parent: Option<Box<SubstrateStackSubstate<'config>>>,
}

impl<'config> SubstrateStackSubstate<'config> {
	pub fn metadata(&self) -> &StackSubstateMetadata<'config> {
		&self.metadata
	}

	pub fn metadata_mut(&mut self) -> &mut StackSubstateMetadata<'config> {
		&mut self.metadata
	}

	pub fn enter(
		&mut self,
		gas_limit: u64,
		is_static: bool,
		frame_id: u64,
		transient_checkpoint: usize,
	) {
		let mut entering = Self {
			metadata: self.metadata.spit_child(gas_limit, is_static),
			parent: None,
			deletes: BTreeSet::new(),
			creates: BTreeSet::new(),
			logs: Vec::new(),
			frame_id,
			transient_checkpoint,
		};
		mem::swap(&mut entering, self);

		self.parent = Some(Box::new(entering));

		sp_io::storage::start_transaction();
	}

	pub fn exit_commit(&mut self) -> Result<(), ExitError> {
		// A child may catch an ordinary gas failure, but cannot recover from
		// exhaustion of a transaction-wide resource budget. Discard before
		// merging storage, logs or deletions into the parent.
		if fp_evm::is_storage_oog() {
			self.exit_discard()?;
			return Err(ExitError::OutOfGas);
		}
		let mut exited = *self.parent.take().expect("Cannot commit on root substate");
		mem::swap(&mut exited, self);

		self.metadata.swallow_commit(exited.metadata)?;
		self.logs.append(&mut exited.logs);
		self.deletes.append(&mut exited.deletes);
		self.creates.append(&mut exited.creates);
		sp_io::storage::commit_transaction();
		Ok(())
	}

	pub fn exit_revert(&mut self) -> Result<usize, ExitError> {
		let checkpoint = self.transient_checkpoint;
		let mut exited = *self.parent.take().expect("Cannot discard on root substate");
		mem::swap(&mut exited, self);
		self.metadata.swallow_revert(exited.metadata)?;

		sp_io::storage::rollback_transaction();
		Ok(checkpoint)
	}

	pub fn exit_discard(&mut self) -> Result<usize, ExitError> {
		let checkpoint = self.transient_checkpoint;
		let mut exited = *self.parent.take().expect("Cannot discard on root substate");
		mem::swap(&mut exited, self);
		self.metadata.swallow_discard(exited.metadata)?;

		sp_io::storage::rollback_transaction();
		Ok(checkpoint)
	}

	pub fn deleted(&self, address: H160) -> bool {
		if self.deletes.contains(&address) {
			return true;
		}

		if let Some(parent) = self.parent.as_ref() {
			return parent.deleted(address);
		}

		false
	}

	pub fn created(&self, address: H160) -> bool {
		if self.creates.contains(&address) {
			return true;
		}

		if let Some(parent) = self.parent.as_ref() {
			return parent.created(address);
		}

		false
	}

	pub fn set_deleted(&mut self, address: H160) {
		self.deletes.insert(address);
	}

	pub fn set_created(&mut self, address: H160) {
		self.creates.insert(address);
	}

	pub fn log(&mut self, address: H160, topics: Vec<H256>, data: Vec<u8>) {
		self.logs.push(Log {
			address,
			topics,
			data,
		});
	}

	fn recursive_is_cold<F: Fn(&Accessed) -> bool>(&self, f: &F) -> bool {
		let local_is_accessed = self.metadata.accessed().as_ref().map(f).unwrap_or(false);
		if local_is_accessed {
			false
		} else {
			self.parent
				.as_ref()
				.map(|p| p.recursive_is_cold(f))
				.unwrap_or(true)
		}
	}
}

#[derive(Default, Clone, Eq, PartialEq)]
pub struct Recorded {
	account_codes: Vec<H160>,
	account_storages: BTreeMap<(H160, H256), bool>,
}

/// Substrate backend for EVM.
pub struct SubstrateStackState<'vicinity, 'config, T> {
	vicinity: &'vicinity Vicinity,
	// Resolve block context at most once per execution, including across nested calls.
	block_number: OnceCell<U256>,
	block_coinbase: OnceCell<H160>,
	block_timestamp: OnceCell<U256>,
	block_base_fee_per_gas: OnceCell<U256>,
	chain_id: OnceCell<U256>,
	substate: SubstrateStackSubstate<'config>,
	transient_storage: BTreeMap<(H160, H256), (H256, u64)>,
	transient_undo: Vec<Vec<((H160, H256), Option<(H256, u64)>)>>,
	transient_undo_len: usize,
	next_frame_id: u64,
	original_storage: BTreeMap<(H160, H256), H256>,
	recorded: Recorded,
	weight_info: Option<WeightInfo>,
	storage_meter: Option<StorageMeter>,
	_marker: PhantomData<T>,
}

impl<'vicinity, 'config, T: Config> SubstrateStackState<'vicinity, 'config, T> {
	fn record_nonce_access(weight_info: &mut WeightInfo) -> Result<(), ExitError> {
		let reads = T::AccountProvider::extra_nonce_reads();
		if reads != 0 {
			weight_info.try_record_ref_time_or_fail(T::DbWeight::get().reads(reads).ref_time())?;
			weight_info
				.try_record_proof_size_or_fail(T::AccountProvider::extra_nonce_proof_size())?;
		}
		Ok(())
	}

	/// Create a new backend with given vicinity.
	pub fn new(
		vicinity: &'vicinity Vicinity,
		metadata: StackSubstateMetadata<'config>,
		weight_info: Option<WeightInfo>,
		storage_limit: Option<u64>,
	) -> Self {
		let storage_meter = storage_limit.map(StorageMeter::new);
		Self {
			vicinity,
			block_number: OnceCell::new(),
			block_coinbase: OnceCell::new(),
			block_timestamp: OnceCell::new(),
			block_base_fee_per_gas: OnceCell::new(),
			chain_id: OnceCell::new(),
			substate: SubstrateStackSubstate {
				metadata,
				deletes: BTreeSet::new(),
				creates: BTreeSet::new(),
				logs: Vec::new(),
				frame_id: 0,
				transient_checkpoint: 0,
				parent: None,
			},
			transient_storage: BTreeMap::new(),
			transient_undo: Vec::new(),
			transient_undo_len: 0,
			next_frame_id: 0,
			_marker: PhantomData,
			original_storage: BTreeMap::new(),
			recorded: Default::default(),
			weight_info,
			storage_meter,
		}
	}

	pub fn weight_info(&self) -> Option<WeightInfo> {
		self.weight_info
	}

	pub fn recorded(&self) -> &Recorded {
		&self.recorded
	}

	pub fn info_mut(&mut self) -> (&mut Option<WeightInfo>, &mut Recorded) {
		(&mut self.weight_info, &mut self.recorded)
	}

	fn record_address_code_read(
		address: H160,
		weight_info: &mut WeightInfo,
		recorded: &mut Recorded,
		create_contract_limit: u64,
	) -> Result<(), ExitError> {
		let maybe_record = !recorded.account_codes.contains(&address);
		// Skip if the address has been already recorded this block
		if maybe_record {
			// First we record account emptiness check.
			// Transfers to EOAs with standard 21_000 gas limit are able to
			// pay for this pov size.
			Self::record_nonce_access(weight_info)?;
			weight_info.try_record_proof_size_or_fail(IS_EMPTY_CHECK_PROOF_SIZE)?;
			if <AccountCodes<T>>::decode_len(address).unwrap_or(0) == 0 {
				return Ok(());
			}

			weight_info.try_record_proof_size_or_fail(ACCOUNT_CODES_METADATA_PROOF_SIZE)?;
			if let Some(meta) = <AccountCodesMetadata<T>>::get(address) {
				weight_info.try_record_proof_size_or_fail(meta.size)?;
			} else {
				weight_info.try_record_proof_size_or_fail(create_contract_limit)?;

				let actual_size = Pallet::<T>::account_code_metadata(address).size;
				if actual_size > create_contract_limit {
					fp_evm::set_storage_oog();
					return Err(ExitError::OutOfGas);
				}
				// Refund unused proof size
				weight_info.refund_proof_size(create_contract_limit.saturating_sub(actual_size));
			}
			recorded.account_codes.push(address);
		}
		Ok(())
	}
}

impl<T: Config> SubstrateStackState<'_, '_, T>
where
	BalanceOf<T>: TryFrom<U256> + Into<U256>,
{
	fn push_transient_undo(&mut self, key: (H160, H256), prev: Option<(H256, u64)>) {
		if self
			.transient_undo
			.last()
			.is_none_or(|chunk| chunk.len() >= TRANSIENT_UNDO_CHUNK_LEN)
		{
			self.transient_undo.push(Vec::new());
		}
		if let Some(chunk) = self.transient_undo.last_mut() {
			chunk.push((key, prev));
			self.transient_undo_len = self.transient_undo_len.saturating_add(1);
		}
	}

	fn rollback_transient_storage(&mut self, checkpoint: usize) {
		while self.transient_undo_len > checkpoint {
			let Some(chunk) = self.transient_undo.last_mut() else {
				self.transient_undo_len = 0;
				break;
			};
			if let Some((key, prev)) = chunk.pop() {
				self.transient_undo_len = self.transient_undo_len.saturating_sub(1);
				match prev {
					Some(entry) => {
						self.transient_storage.insert(key, entry);
					}
					None => {
						self.transient_storage.remove(&key);
					}
				}
			}
			if chunk.is_empty() {
				self.transient_undo.pop();
			}
		}
	}

	fn record_mapping_reads(&mut self, reads: u64) -> Result<(), ExitError> {
		let weight = crate::account_cost::weight::<T>(reads);
		// Mapping work uses the transaction-wide external meter. Charging the
		// frame's gasometer would change opcode costs and forwarded call gas.
		// Keep this reservation before the read, including on failed subcalls.
		if let Some(info) = self.weight_info.as_mut() {
			info.try_record_ref_time_or_fail(weight.ref_time())?;
			info.try_record_proof_size_or_fail(weight.proof_size())?;
		}
		Ok(())
	}
}

impl<T: Config> BackendT for SubstrateStackState<'_, '_, T>
where
	BalanceOf<T>: TryFrom<U256> + Into<U256>,
{
	fn gas_price(&self) -> U256 {
		self.vicinity.gas_price
	}
	fn origin(&self) -> H160 {
		self.vicinity.origin
	}

	fn block_hash(&self, number: U256) -> H256 {
		if number > U256::from(u32::MAX) {
			H256::default()
		} else {
			T::BlockHashMapping::block_hash(number.as_u32())
		}
	}

	fn block_number(&self) -> U256 {
		*self.block_number.get_or_init(|| {
			let number: u128 = frame_system::Pallet::<T>::block_number().unique_saturated_into();
			U256::from(number)
		})
	}

	fn block_coinbase(&self) -> H160 {
		*self.block_coinbase.get_or_init(Pallet::<T>::find_author)
	}

	fn block_timestamp(&self) -> U256 {
		*self.block_timestamp.get_or_init(|| {
			let now: u128 = T::Timestamp::now().unique_saturated_into();
			U256::from(now / 1000)
		})
	}

	fn block_difficulty(&self) -> U256 {
		U256::zero()
	}

	fn block_randomness(&self) -> Option<H256> {
		None
	}

	fn block_gas_limit(&self) -> U256 {
		T::BlockGasLimit::get()
	}

	fn block_base_fee_per_gas(&self) -> U256 {
		*self
			.block_base_fee_per_gas
			.get_or_init(|| T::FeeCalculator::min_gas_price().0)
	}

	fn chain_id(&self) -> U256 {
		*self.chain_id.get_or_init(|| U256::from(T::ChainId::get()))
	}

	fn exists(&self, _address: H160) -> bool {
		true
	}

	fn basic(&self, address: H160) -> evm::backend::Basic {
		let (account, _) = Pallet::<T>::account_basic(&address);

		evm::backend::Basic {
			balance: account.balance,
			nonce: account.nonce,
		}
	}

	fn code(&self, address: H160) -> Vec<u8> {
		<AccountCodes<T>>::get(address)
	}

	fn storage(&self, address: H160, index: H256) -> H256 {
		<AccountStorages<T>>::get(address, index)
	}

	fn transient_storage(&self, address: H160, index: H256) -> H256 {
		self.transient_storage
			.get(&(address, index))
			.map_or_else(H256::default, |(value, _)| *value)
	}

	fn original_storage(&self, address: H160, index: H256) -> Option<H256> {
		Some(
			self.original_storage
				.get(&(address, index))
				.cloned()
				.unwrap_or_else(|| self.storage(address, index)),
		)
	}
}

impl<'config, T: Config> StackStateT<'config> for SubstrateStackState<'_, 'config, T>
where
	BalanceOf<T>: TryFrom<U256> + Into<U256>,
{
	fn metadata(&self) -> &StackSubstateMetadata<'config> {
		self.substate.metadata()
	}

	fn metadata_mut(&mut self) -> &mut StackSubstateMetadata<'config> {
		self.substate.metadata_mut()
	}

	fn enter(&mut self, gas_limit: u64, is_static: bool) {
		self.next_frame_id = self.next_frame_id.saturating_add(1);
		let frame_id = self.next_frame_id;
		let checkpoint = self.transient_undo_len;
		self.substate
			.enter(gas_limit, is_static, frame_id, checkpoint)
	}

	fn exit_commit(&mut self) -> Result<(), ExitError> {
		let checkpoint = self.substate.transient_checkpoint;
		if fp_evm::is_storage_oog() {
			self.rollback_transient_storage(checkpoint);
		}
		self.substate.exit_commit()?;
		if self.substate.parent.is_none() {
			self.transient_undo.clear();
			self.transient_undo_len = 0;
		}
		Ok(())
	}

	fn exit_revert(&mut self) -> Result<(), ExitError> {
		let checkpoint = self.substate.exit_revert()?;
		self.rollback_transient_storage(checkpoint);
		Ok(())
	}

	fn exit_discard(&mut self) -> Result<(), ExitError> {
		let checkpoint = self.substate.exit_discard()?;
		self.rollback_transient_storage(checkpoint);
		Ok(())
	}

	fn is_empty(&self, address: H160) -> bool {
		Pallet::<T>::is_account_empty(&address)
	}

	fn deleted(&self, address: H160) -> bool {
		self.substate.deleted(address)
	}

	fn created(&self, address: H160) -> bool {
		self.substate.created(address)
	}

	fn inc_nonce(&mut self, address: H160) -> Result<(), ExitError> {
		let (reads, writes) = T::AccountProvider::extra_nonce_write_counts();
		if reads != 0 || writes != 0 {
			self.record_external_cost(
				Some(T::DbWeight::get().reads_writes(reads, writes).ref_time()),
				Some(T::AccountProvider::extra_nonce_proof_size()),
				None,
			)?;
		}
		// Nonce mapping reads are prepaid by the transaction, authorization or
		// CREATE opcode, before EVM's required nonce-before-gas ordering.
		let account_id = T::AddressMapping::into_account_id(address);
		let nonce_account_id = T::AddressMapping::nonce_account_id(address);
		T::AccountProvider::try_inc_account_nonce(nonce_account_id.as_ref().unwrap_or(&account_id))
	}

	fn set_storage(&mut self, address: H160, index: H256, value: H256) {
		// We cache the current value if this is the first time we modify it
		// in the transaction.
		use alloc::collections::btree_map::Entry::Vacant;
		if let Vacant(e) = self.original_storage.entry((address, index)) {
			let original = <AccountStorages<T>>::get(address, index);
			// No need to cache if same value.
			if original != value {
				e.insert(original);
			}
		}

		// Then we insert or remove the entry based on the value.
		if value == H256::default() {
			log::debug!(
				target: "evm",
				"Removing storage for {:?} [index: {:?}]",
				address,
				index,
			);
			<AccountStorages<T>>::remove(address, index);
		} else {
			log::debug!(
				target: "evm",
				"Updating storage for {:?} [index: {:?}, value: {:?}]",
				address,
				index,
				value,
			);
			<AccountStorages<T>>::insert(address, index, value);
		}
	}

	fn set_transient_storage(&mut self, address: H160, key: H256, value: H256) {
		if self.substate.parent.is_none() {
			if value == H256::default() {
				self.transient_storage.remove(&(address, key));
			} else {
				self.transient_storage
					.insert((address, key), (value, self.substate.frame_id));
			}
			return;
		}
		let frame_id = self.substate.frame_id;
		let prev = self
			.transient_storage
			.insert((address, key), (value, frame_id));
		if !matches!(prev, Some((_, prev_frame)) if prev_frame == frame_id) {
			self.push_transient_undo((address, key), prev);
		}
	}

	fn reset_storage(&mut self, address: H160) {
		#[allow(deprecated)]
		let _ = <AccountStorages<T>>::remove_prefix(address, None);
	}

	fn log(&mut self, address: H160, topics: Vec<H256>, data: Vec<u8>) {
		self.substate.log(address, topics, data)
	}

	fn set_deleted(&mut self, address: H160) {
		self.substate.set_deleted(address)
	}

	fn set_created(&mut self, address: H160) {
		self.substate.set_created(address);
	}

	fn set_code(
		&mut self,
		address: H160,
		code: Vec<u8>,
		caller: Option<H160>,
	) -> Result<(), ExitError> {
		// CREATE cleanup calls this even if exit_commit failed. Never install
		// code outside the discarded frame after global resource exhaustion.
		if fp_evm::is_storage_oog() {
			return Err(ExitError::OutOfGas);
		}
		log::debug!(
			target: "evm",
			"Inserting code ({} bytes) at {:?}",
			code.len(),
			address
		);
		// Charged before the CREATE frame commits (ExternalOperation::Write),
		// or upfront for EIP-7702 authorizations.
		Pallet::<T>::create_account(address, code, caller)
	}

	fn transfer(&mut self, transfer: Transfer) -> Result<(), ExitError> {
		// Reserved in the external resource meter by the calling opcode or
		// transaction admission before entering the recipient's CALL frame.
		// Single choke point for native value movement inside the EVM: the
		// transaction value, CALL / CALLCODE, CREATE / CREATE2 endowments and
		// SELFDESTRUCT beneficiary payouts all arrive here at any call depth.
		if !transfer.value.is_zero() && !T::AddressMapping::is_value_transfer_allowed() {
			return Err(ExitError::Other("native value transfer is frozen".into()));
		}
		let source = T::AddressMapping::into_account_id(transfer.source);
		let target = T::AddressMapping::into_account_id(transfer.target);

		// Adjust decimals
		let value_sub =
			T::BalanceConverter::into_substrate_balance(EvmBalance::new(transfer.value))
				.ok_or(ExitError::OutOfFund)?;

		// `Currency::transfer` skips the balance and lock/freeze checks for a self-transfer.
		if source == target
			&& T::Currency::reducible_balance(&source, Preservation::Expendable, Fortitude::Polite)
				< value_sub.0.unique_saturated_into()
		{
			return Err(ExitError::OutOfFund);
		}

		T::Currency::transfer(
			&source,
			&target,
			value_sub.0.unique_saturated_into(),
			ExistenceRequirement::AllowDeath,
		)
		.map_err(|_| ExitError::OutOfFund)
	}

	fn reset_balance(&mut self, _address: H160) {
		// Do nothing on reset balance in Substrate.
		//
		// This function exists in EVM because a design issue
		// (arguably a bug) in SELFDESTRUCT that can cause total
		// issuance to be reduced. We do not need to replicate this.
	}

	fn touch(&mut self, _address: H160) {
		// Do nothing on touch in Substrate.
		//
		// EVM pallet considers all accounts to exist, and distinguish
		// only empty and non-empty accounts. This avoids many of the
		// subtle issues in EIP-161.
	}

	fn is_cold(&self, address: H160) -> bool {
		self.substate
			.recursive_is_cold(&|a| a.accessed_addresses.contains(&address))
	}

	fn is_storage_cold(&self, address: H160, key: H256) -> bool {
		self.substate
			.recursive_is_cold(&|a: &Accessed| a.accessed_storage.contains(&(address, key)))
	}

	fn code_size(&self, address: H160) -> U256 {
		U256::from(<Pallet<T>>::account_code_metadata(address).size)
	}

	fn code_hash(&self, address: H160) -> H256 {
		<Pallet<T>>::account_code_metadata(address).hash
	}

	fn record_external_operation(&mut self, op: evm::ExternalOperation) -> Result<(), ExitError> {
		// IsEmpty runs during dynamic-gas calculation, before the opcode charge
		// can fail. Prepay its mapping lookup before the executor reads storage.
		if matches!(op, ExternalOperation::Write(_) | ExternalOperation::IsEmpty) {
			self.record_mapping_reads(1)?;
		}
		let size_limit: u64 = self
			.metadata()
			.gasometer()
			.config()
			.create_contract_limit
			.unwrap_or_default() as u64;
		let (weight_info, recorded) = self.info_mut();

		if let Some(weight_info) = weight_info {
			match op {
				ExternalOperation::AccountBasicRead => {
					Self::record_nonce_access(weight_info)?;
					weight_info.try_record_proof_size_or_fail(ACCOUNT_BASIC_PROOF_SIZE)?;
				}
				ExternalOperation::AddressCodeRead(address) => {
					Self::record_address_code_read(address, weight_info, recorded, size_limit)?;
				}
				ExternalOperation::IsEmpty => {
					Self::record_nonce_access(weight_info)?;
					// The patched gasometer also uses this pre-read hook for
					// SELFDESTRUCT's source balance; cover either account proof.
					weight_info.try_record_proof_size_or_fail(
						IS_EMPTY_CHECK_PROOF_SIZE.max(ACCOUNT_BASIC_PROOF_SIZE),
					)?;
				}
				ExternalOperation::Write(len) => {
					weight_info.try_record_proof_size_or_fail(WRITE_PROOF_SIZE)?;

					if let Some(storage_meter) = self.storage_meter.as_mut() {
						// Record the number of bytes written to storage when deploying a contract.
						let storage_growth = ACCOUNT_CODES_KEY_SIZE
							.saturating_add(ACCOUNT_CODES_METADATA_PROOF_SIZE)
							.saturating_add(len.as_u64());
						storage_meter
							.record(storage_growth)
							.map_err(|_| ExitError::OutOfGas)?;
					}
				}
				ExternalOperation::DelegationResolution(address) => {
					Self::record_address_code_read(address, weight_info, recorded, size_limit)?;
				}
			};
		}
		Ok(())
	}

	fn record_external_dynamic_opcode_cost(
		&mut self,
		opcode: Opcode,
		gas_cost: GasCost,
		target: evm::gasometer::StorageTarget,
	) -> Result<(), ExitError> {
		let reads = match opcode {
			Opcode::BALANCE | Opcode::SELFBALANCE | Opcode::EXTCODEHASH => 1,
			// Charge both transfer mappings before allocating the callee's gas,
			// even for zero value (the executor still calls transfer).
			// Target existence is already charged by the early IsEmpty hook.
			Opcode::CALL | Opcode::CALLCODE => 2,
			// Three basic reads, two nonce updates and two transfer mappings.
			Opcode::CREATE | Opcode::CREATE2 => 7,
			// Source balance and target existence were charged before dynamic gas;
			// prepay the remaining balance read, deletion and two transfer mappings.
			Opcode::SUICIDE => 4,
			_ => 0,
		};
		self.record_mapping_reads(reads)?;

		if let Some(storage_meter) = self.storage_meter.as_mut() {
			storage_meter
				.record_dynamic_opcode_cost(opcode, gas_cost, target)
				.map_err(|_| ExitError::OutOfGas)?;
		}

		// If account code or storage slot is in the overlay it is already accounted for and early exit
		let accessed_storage: Option<AccessedStorage> = match target {
			StorageTarget::Address(address) => {
				if self.recorded().account_codes.contains(&address) {
					return Ok(());
				} else {
					Some(AccessedStorage::AccountCodes(address))
				}
			}
			StorageTarget::Slot(address, index) => {
				if self
					.recorded()
					.account_storages
					.contains_key(&(address, index))
				{
					return Ok(());
				} else {
					Some(AccessedStorage::AccountStorages((address, index)))
				}
			}
			_ => None,
		};

		let size_limit: u64 = self
			.metadata()
			.gasometer()
			.config()
			.create_contract_limit
			.unwrap_or_default() as u64;
		let (weight_info, recorded) = self.info_mut();

		if let Some(weight_info) = weight_info {
			// proof_size_limit is None indicates no need to record proof size, return directly.
			if weight_info.proof_size_limit.is_none() {
				return Ok(());
			};

			let mut record_account_codes_proof_size =
				|address: H160, empty_check: bool| -> Result<(), ExitError> {
					let mut base_size = ACCOUNT_CODES_METADATA_PROOF_SIZE;
					if empty_check {
						Self::record_nonce_access(weight_info)?;
						base_size = base_size.saturating_add(IS_EMPTY_CHECK_PROOF_SIZE);
					}
					weight_info.try_record_proof_size_or_fail(base_size)?;

					if let Some(meta) = <AccountCodesMetadata<T>>::get(address) {
						weight_info.try_record_proof_size_or_fail(meta.size)?;
					} else if let Some(remaining_proof_size) = weight_info.remaining_proof_size() {
						let pre_size = remaining_proof_size.min(size_limit);
						weight_info.try_record_proof_size_or_fail(pre_size)?;

						let actual_size = Pallet::<T>::account_code_metadata(address).size;
						if actual_size > pre_size {
							return Err(ExitError::OutOfGas);
						}
						// Refund unused proof size
						weight_info.refund_proof_size(pre_size.saturating_sub(actual_size));
					}

					Ok(())
				};

			// Proof size is fixed length for writes (a 32-byte hash in a merkle trie), and
			// the full key/value for reads. For read and writes over the same storage, the full value
			// is included.
			// For cold reads involving code (call, callcode, staticcall and delegatecall):
			//	- We depend on https://github.com/paritytech/frontier/pull/893
			//	- Try to get the cached size or compute it on the fly
			//	- We record the actual size after caching, refunding the difference between it and the initially deducted
			//	contract size limit.
			match opcode {
				Opcode::BALANCE => {
					Self::record_nonce_access(weight_info)?;
					weight_info.try_record_proof_size_or_fail(ACCOUNT_BASIC_PROOF_SIZE)?;
				}
				Opcode::EXTCODESIZE | Opcode::EXTCODECOPY | Opcode::EXTCODEHASH => {
					if let Some(AccessedStorage::AccountCodes(address)) = accessed_storage {
						record_account_codes_proof_size(address, false)?;
						recorded.account_codes.push(address);
					}
				}
				Opcode::CALLCODE | Opcode::CALL | Opcode::DELEGATECALL | Opcode::STATICCALL => {
					if let Some(AccessedStorage::AccountCodes(address)) = accessed_storage {
						record_account_codes_proof_size(address, true)?;
						recorded.account_codes.push(address);
					}
				}
				Opcode::SLOAD => {
					if let Some(AccessedStorage::AccountStorages((address, index))) =
						accessed_storage
					{
						weight_info.try_record_proof_size_or_fail(ACCOUNT_STORAGE_PROOF_SIZE)?;
						recorded.account_storages.insert((address, index), true);
					}
				}
				Opcode::SSTORE => {
					if let Some(AccessedStorage::AccountStorages((address, index))) =
						accessed_storage
					{
						let size = WRITE_PROOF_SIZE.saturating_add(ACCOUNT_STORAGE_PROOF_SIZE);
						weight_info.try_record_proof_size_or_fail(size)?;
						recorded.account_storages.insert((address, index), true);
					}
				}
				Opcode::CREATE | Opcode::CREATE2 => {
					weight_info.try_record_proof_size_or_fail(WRITE_PROOF_SIZE)?;
				}
				// When calling SUICIDE a target account will receive the self destructing
				// address's balance. We need to account for both:
				//	- Target basic account read
				//	- 5 bytes of `decode_len`
				Opcode::SUICIDE => {
					Self::record_nonce_access(weight_info)?;
					weight_info.try_record_proof_size_or_fail(IS_EMPTY_CHECK_PROOF_SIZE)?;
				}
				// Rest of dynamic opcodes that do not involve proof size recording, do nothing
				_ => return Ok(()),
			};
		}

		Ok(())
	}

	fn record_external_cost(
		&mut self,
		ref_time: Option<u64>,
		proof_size: Option<u64>,
		storage_growth: Option<u64>,
	) -> Result<(), ExitError> {
		let weight_info = if let (Some(weight_info), _) = self.info_mut() {
			weight_info
		} else {
			return Ok(());
		};

		if let Some(amount) = ref_time {
			weight_info.try_record_ref_time_or_fail(amount)?;
		}
		if let Some(amount) = proof_size {
			weight_info.try_record_proof_size_or_fail(amount)?;
		}
		if let Some(storage_meter) = self.storage_meter.as_mut() {
			if let Some(amount) = storage_growth {
				storage_meter
					.record(amount)
					.map_err(|_| ExitError::OutOfGas)?;
			}
		}
		Ok(())
	}

	fn refund_external_cost(&mut self, ref_time: Option<u64>, proof_size: Option<u64>) {
		if let Some(weight_info) = self.weight_info.as_mut() {
			if let Some(amount) = ref_time {
				weight_info.refund_ref_time(amount);
			}
			if let Some(amount) = proof_size {
				weight_info.refund_proof_size(amount);
			}
		}
	}
}

#[cfg(feature = "forbid-evm-reentrancy")]
#[cfg(test)]
mod tests {
	use super::*;
	use crate::mock::{MockPrecompileSet, Test};
	use evm::ExitSucceed;
	use sp_io::TestExternalities;

	macro_rules! assert_matches {
		( $left:expr, $(|)? $( $pattern:pat_param )|+ $( if $guard: expr )? $(,)? ) => {
			match $left {
				$( $pattern )|+ $( if $guard )? => {}
				ref left_val => panic!("assertion failed: `{:?}` does not match `{}`",
					left_val, stringify!($($pattern)|+ $(if $guard)?))
			}
		};
		( $left:expr, $(|)? $( $pattern:pat_param )|+ $( if $guard: expr )?, $($arg:tt)+ ) => {
			match $left {
				$( $pattern )|+ $( if $guard )? => {}
				ref left_val => panic!("assertion failed: `{:?}` does not match `{}`",
					left_val, stringify!($($pattern)|+ $(if $guard)?))
			}
		};
	}

	#[test]
	fn test_evm_reentrancy() {
		TestExternalities::new_empty().execute_with(|| {
			let config = evm::Config::istanbul();

			let measured_proof_size_before = get_proof_size().unwrap_or_default();
			// Should fail with the appropriate error if there is reentrancy
			let res = Runner::<Test>::execute(
				H160::default(),
				U256::default(),
				100_000,
				None,
				None,
				&config,
				&MockPrecompileSet,
				false,
				None,
				None,
				measured_proof_size_before,
				Weight::zero(),
				|_| {
					let measured_proof_size_before2 = get_proof_size().unwrap_or_default();
					let res = Runner::<Test>::execute(
						H160::default(),
						U256::default(),
						100_000,
						None,
						None,
						&config,
						&MockPrecompileSet,
						false,
						None,
						None,
						measured_proof_size_before2,
						Weight::zero(),
						|_| (ExitReason::Succeed(ExitSucceed::Stopped), ()),
					);
					assert_matches!(
						res,
						Err(RunnerError {
							error: Error::<Test>::Reentrancy,
							..
						})
					);
					(ExitReason::Error(ExitError::CallTooDeep), ())
				},
			);
			assert_matches!(
				res,
				Ok(ExecutionInfoV2 {
					exit_reason: ExitReason::Error(ExitError::CallTooDeep),
					..
				})
			);

			let measured_proof_size_before = get_proof_size().unwrap_or_default();
			// Should succeed if there is no reentrancy
			let res = Runner::<Test>::execute(
				H160::default(),
				U256::default(),
				100_000,
				None,
				None,
				&config,
				&MockPrecompileSet,
				false,
				None,
				None,
				measured_proof_size_before,
				Weight::zero(),
				|_| (ExitReason::Succeed(ExitSucceed::Stopped), ()),
			);
			assert!(res.is_ok());
		});
	}
}
