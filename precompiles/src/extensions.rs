extern crate alloc;

use alloc::format;

use frame_support::dispatch::{DispatchInfo, GetDispatchInfo, PostDispatchInfo};
use frame_support::traits::Get;
use frame_system::RawOrigin;
use pallet_admin_utils::{PrecompileEnable, PrecompileEnum};
use pallet_evm::{
    AddressMapping, BalanceConverter, EvmBalance, ExitError, GasWeightMapping, Precompile,
    PrecompileFailure, PrecompileHandle, PrecompileResult,
};
use precompile_utils::EvmResult;
use precompile_utils::prelude::RuntimeHelper;
use sp_core::{H160, U256, blake2_256};
use sp_runtime::traits::{Dispatchable, ExtensionPostDispatchWeightHandler};
use sp_std::vec::Vec;
use subtensor_runtime_common::with_evm_context;

pub(crate) const STORAGE_WORD_GAS: u64 = 3;

pub(crate) trait PrecompileHandleExt: PrecompileHandle {
    fn caller_account_id<R>(&mut self) -> EvmResult<R::AccountId>
    where
        R: frame_system::Config + pallet_evm::Config,
        <R as pallet_evm::Config>::AddressMapping: AddressMapping<R::AccountId>,
    {
        self.mapped_account_id::<R>(self.context().caller)
    }

    /// Reserve external weight before the infallible mapping reads storage.
    fn mapped_account_id<R>(&mut self, address: H160) -> EvmResult<R::AccountId>
    where
        R: pallet_evm::Config,
        R::AddressMapping: AddressMapping<R::AccountId>,
    {
        pallet_evm::account_cost::record_precompile_mapping_cost::<R>(self)?;
        Ok(<R::AddressMapping as AddressMapping<R::AccountId>>::into_account_id(address))
    }

    fn record_db_reads<R>(&mut self, reads: u64) -> EvmResult<()>
    where
        R: frame_system::Config + pallet_evm::Config,
    {
        self.record_cost(RuntimeHelper::<R>::db_read_gas_cost().saturating_mul(reads))?;
        Ok(())
    }

    /// Charge proportional word gas and PoV proof size for a storage value of `total_len` bytes.
    fn record_storage_read_len(&mut self, total_len: u32) -> EvmResult<()> {
        let len = u64::from(total_len);
        self.record_cost(len.div_ceil(32).saturating_mul(STORAGE_WORD_GAS))?;
        self.record_external_cost(None, Some(len), None)?;
        Ok(())
    }

    /// Charge one DB read plus proportional word gas and PoV proof size for reading a
    /// variable-length storage value before decoding it.
    fn record_storage_read_bytes<R>(&mut self, key: &[u8]) -> EvmResult<()>
    where
        R: frame_system::Config + pallet_evm::Config,
    {
        self.record_db_reads::<R>(1)?;
        if let Some(total_len) = sp_io::storage::read(key, &mut [], 0) {
            self.record_storage_read_len(total_len)?;
        }
        Ok(())
    }

    /// Charge one DB read plus proportional byte metering and decode a SCALE sequence's compact length.
    fn read_storage_seq_len<R>(&mut self, key: &[u8]) -> EvmResult<u32>
    where
        R: frame_system::Config + pallet_evm::Config,
    {
        self.record_db_reads::<R>(1)?;
        let mut prefix = [0u8; 5];
        let Some(total_len) = sp_io::storage::read(key, &mut prefix, 0) else {
            return Ok(0);
        };
        self.record_storage_read_len(total_len)?;
        let read_len = usize::try_from(total_len)
            .unwrap_or(prefix.len())
            .min(prefix.len());
        let mut slice = prefix.get(..read_len).unwrap_or_default();
        Ok(<codec::Compact<u32> as codec::Decode>::decode(&mut slice).map_or(0, |len| len.0))
    }

    fn record_db_writes<R>(&mut self, writes: u64) -> EvmResult<()>
    where
        R: frame_system::Config + pallet_evm::Config,
    {
        self.record_cost(RuntimeHelper::<R>::db_write_gas_cost().saturating_mul(writes))?;

        Ok(())
    }

    fn try_convert_apparent_value<R>(&self) -> EvmResult<U256>
    where
        R: pallet_evm::Config,
    {
        let amount = EvmBalance::new(self.context().apparent_value);
        let result = <R as pallet_evm::Config>::BalanceConverter::into_substrate_balance(amount)
            .ok_or(PrecompileFailure::Error {
                exit_status: ExitError::Other(
                    "error converting balance from ETH to subtensor".into(),
                ),
            })?;
        Ok(result.into())
    }

    /// Dispatches a runtime call, but also checks and records the gas costs.
    fn try_dispatch_runtime_call<R, Call>(
        &mut self,
        call: Call,
        origin: RawOrigin<R::AccountId>,
    ) -> EvmResult<()>
    where
        R: frame_system::Config
            + pallet_evm::Config
            + pallet_subtensor::Config
            + pallet_shield::Config
            + pallet_subtensor_proxy::Config,
        <R as frame_system::Config>::RuntimeCall: From<Call>,
        <R as frame_system::Config>::RuntimeCall:
            GetDispatchInfo + Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo>,
        <R as frame_system::Config>::RuntimeOrigin: From<RawOrigin<R::AccountId>> + Clone,
    {
        let call = <R as frame_system::Config>::RuntimeCall::from(call);
        let info = GetDispatchInfo::get_dispatch_info(&call);
        self.dispatch_with_info::<R>(call, origin, info)
    }

    /// Dispatches a stake exit signed by `coldkey`, sizing its `StakingHotkeys` walk
    /// allowance to the coldkey's current list instead of the declared cap.
    ///
    /// The declared weight of an unstake-side call reserves its walks over the longest list
    /// a coldkey may hold (one walk, or one per envelope slot for `unstake_all*`), because
    /// a transaction's weight is fixed before earlier extrinsics in its block can grow that
    /// list. Here the list is read and the call dispatched with nothing in between, so the
    /// gas limit only has to cover the walks this coldkey can perform. Calls that declare
    /// no walk dispatch unchanged.
    fn try_dispatch_stake_exit<R>(
        &mut self,
        call: pallet_subtensor::Call<R>,
        coldkey: R::AccountId,
    ) -> EvmResult<()>
    where
        R: frame_system::Config
            + pallet_evm::Config
            + pallet_subtensor::Config
            + pallet_shield::Config
            + pallet_subtensor_proxy::Config,
        <R as frame_system::Config>::RuntimeCall: From<pallet_subtensor::Call<R>>,
        <R as frame_system::Config>::RuntimeCall:
            GetDispatchInfo + Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo>,
        <R as frame_system::Config>::RuntimeOrigin: From<RawOrigin<R::AccountId>> + Clone,
    {
        let walks = pallet_subtensor::Pallet::<R>::declared_staking_hotkeys_walks(&call);
        let call = <R as frame_system::Config>::RuntimeCall::from(call);
        let mut info = GetDispatchInfo::get_dispatch_info(&call);

        if walks > 0 {
            // Account for the immediate list-length read in the external resource
            // meter without adding an opcode gas surcharge to legacy stake exits.
            let read = <R as frame_system::Config>::DbWeight::get().reads(1);
            self.record_external_cost(Some(read.ref_time()), Some(read.proof_size()), None)?;
            info.call_weight = info.call_weight.saturating_sub(
                pallet_subtensor::Pallet::<R>::staking_hotkeys_walk_unused(&coldkey, walks),
            );
        }

        self.dispatch_with_info::<R>(call, RawOrigin::Signed(coldkey), info)
    }

    /// Checks `info` against the remaining gas, reserves it, dispatches `call`, then charges the
    /// weight the dispatch reports (capped at `info`) and refunds the rest.
    fn dispatch_with_info<R>(
        &mut self,
        call: <R as frame_system::Config>::RuntimeCall,
        origin: RawOrigin<R::AccountId>,
        info: DispatchInfo,
    ) -> EvmResult<()>
    where
        R: frame_system::Config + pallet_evm::Config,
        <R as frame_system::Config>::RuntimeCall:
            Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo>,
        <R as frame_system::Config>::RuntimeOrigin: From<RawOrigin<R::AccountId>>,
    {
        let remaining_gas = self.remaining_gas();
        let valid_weight =
            <R as pallet_evm::Config>::GasWeightMapping::gas_to_weight(remaining_gas, false)
                .ref_time();
        if info.total_weight().ref_time() > valid_weight {
            // Input handling may already have spent part of this frame's gas. Exhaust
            // only its remaining budget, never the parent transaction's gasometer.
            self.record_cost(remaining_gas)?;
            return Err(PrecompileFailure::Error {
                exit_status: ExitError::OutOfGas,
            });
        }

        self.record_external_cost(
            Some(info.total_weight().ref_time()),
            Some(info.total_weight().proof_size()),
            None,
        )?;

        let origin = <R as frame_system::Config>::RuntimeOrigin::from(origin);

        match with_evm_context(|| call.dispatch(origin)) {
            Ok(mut post_info) => {
                post_info.set_extension_weight(&info);
                log::debug!("Dispatch succeeded. Post info: {post_info:?}");
                self.charge_and_refund_after_dispatch::<R>(&info, &post_info)?;

                Ok(())
            }
            Err(e) => {
                let err_str: &'static str = e.into();
                let mut post_info = e.post_info;
                post_info.set_extension_weight(&info);
                log::info!("Precompile dispatch failed. message as: {e:?}");
                self.charge_and_refund_after_dispatch::<R>(&info, &post_info)?;

                Err(PrecompileFailure::Error {
                    exit_status: ExitError::Other(
                        format!("dispatch execution failed: {err_str}").into(),
                    ),
                })
            }
        }
    }

    fn charge_and_refund_after_dispatch<R>(
        &mut self,
        info: &DispatchInfo,
        post_info: &PostDispatchInfo,
    ) -> EvmResult<()>
    where
        R: frame_system::Config + pallet_evm::Config,
    {
        // `Pays` decides whether the native fee is charged; gas is the EVM's weight meter
        // and must always cover the weight the dispatch consumed, or a `Pays::No` call
        // runs at zero gas and the block accounts none of its execution time.
        let actual_weight = post_info.calc_actual_weight(info);
        let cost = <R as pallet_evm::Config>::GasWeightMapping::weight_to_gas(actual_weight);
        self.record_cost(cost)?;

        self.refund_external_cost(
            Some(
                info.total_weight()
                    .ref_time()
                    .saturating_sub(actual_weight.ref_time()),
            ),
            Some(
                info.total_weight()
                    .proof_size()
                    .saturating_sub(actual_weight.proof_size()),
            ),
        );

        Ok(())
    }
}

impl<T> PrecompileHandleExt for T where T: PrecompileHandle {}

pub trait PrecompileExt<AccountId: From<[u8; 32]>>: Precompile {
    const INDEX: u64;

    // ss58 public key i.e., the contract sends funds it received to the destination address from
    // the method parameter.
    fn account_id() -> AccountId {
        let hash = H160::from_low_u64_be(Self::INDEX);
        let prefix = b"evm:";

        // Concatenate prefix and ethereum address
        let mut combined = Vec::new();
        combined.extend_from_slice(prefix);
        combined.extend_from_slice(hash.as_bytes());

        let hash = blake2_256(&combined);

        hash.into()
    }

    fn try_execute<R>(
        handle: &mut impl PrecompileHandle,
        precompile_enum: PrecompileEnum,
    ) -> Option<PrecompileResult>
    where
        R: frame_system::Config + pallet_admin_utils::Config,
    {
        if PrecompileEnable::<R>::get(&precompile_enum) {
            Some(Self::execute(handle))
        } else {
            Some(Err(PrecompileFailure::Error {
                exit_status: ExitError::Other(
                    format!("Precompile {precompile_enum:?} is disabled").into(),
                ),
            }))
        }
    }
}

// allowing unreachable for the whole module fixes clippy reports about precompile macro
// implementation for `TestPrecompile`, that couldn't be fixed granularly
#[allow(unreachable_code)]
#[cfg(test)]
mod test {
    use super::*;

    use sp_core::crypto::AccountId32;

    #[test]
    fn ss58_address_from_index_works() {
        assert_eq!(
            TestPrecompile::account_id(),
            AccountId32::from([
                0x3a, 0x86, 0x18, 0xfb, 0xbb, 0x1b, 0xbc, 0x47, 0x86, 0x64, 0xff, 0x53, 0x46, 0x18,
                0x0c, 0x35, 0xd0, 0x9f, 0xac, 0x26, 0xf2, 0x02, 0x70, 0x85, 0xb3, 0x1c, 0x56, 0xc1,
                0x06, 0x3c, 0x1c, 0xd3,
            ])
        );
    }

    struct TestPrecompile;

    impl PrecompileExt<AccountId32> for TestPrecompile {
        const INDEX: u64 = 2051;
    }

    #[precompile_utils::precompile]
    impl TestPrecompile {}
}
