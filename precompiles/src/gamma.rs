use core::marker::PhantomData;

use frame_support::BoundedVec;
use frame_support::dispatch::{DispatchInfo, GetDispatchInfo, PostDispatchInfo};
use frame_support::traits::{ConstU32, IsSubType};
use frame_system::RawOrigin;
use pallet_evm::{
    AddressMapping, ExitError, GasWeightMapping, PrecompileFailure, PrecompileHandle,
};
use pallet_subtensor::weights::WeightInfo;
use precompile_utils::EvmResult;
use precompile_utils::prelude::{BoundedString, UnboundedBytes};
use sp_core::H256;
use sp_runtime::DispatchError;
use sp_runtime::traits::{AsSystemOriginSigner, Dispatchable};
use sp_std::vec::Vec;
use subtensor_runtime_common::{AlphaBalance, GammaBalance, NetUid, TaoBalance, Token};

use crate::{PrecompileExt, PrecompileHandleExt};

pub struct GammaPrecompile<R>(PhantomData<R>);

impl<R> PrecompileExt<R::AccountId> for GammaPrecompile<R>
where
    R: frame_system::Config
        + pallet_evm::Config
        + pallet_subtensor::Config
        + pallet_shield::Config
        + pallet_subtensor_proxy::Config
        + Send
        + Sync
        + scale_info::TypeInfo,
    R::AccountId: From<[u8; 32]> + Into<[u8; 32]>,
    <R as frame_system::Config>::RuntimeOrigin: AsSystemOriginSigner<R::AccountId> + Clone,
    <R as frame_system::Config>::RuntimeCall: From<pallet_subtensor::Call<R>>
        + GetDispatchInfo
        + Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo>
        + IsSubType<pallet_subtensor::Call<R>>,
    <R as pallet_evm::Config>::AddressMapping: AddressMapping<R::AccountId>,
{
    const INDEX: u64 = 2068;
}

#[precompile_utils::precompile]
impl<R> GammaPrecompile<R>
where
    R: frame_system::Config
        + pallet_evm::Config
        + pallet_subtensor::Config
        + pallet_shield::Config
        + pallet_subtensor_proxy::Config
        + Send
        + Sync
        + scale_info::TypeInfo,
    R::AccountId: From<[u8; 32]> + Into<[u8; 32]>,
    <R as frame_system::Config>::RuntimeOrigin: AsSystemOriginSigner<R::AccountId> + Clone,
    <R as frame_system::Config>::RuntimeCall: From<pallet_subtensor::Call<R>>
        + GetDispatchInfo
        + Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo>
        + IsSubType<pallet_subtensor::Call<R>>,
    <R as pallet_evm::Config>::AddressMapping: AddressMapping<R::AccountId>,
{
    #[precompile::public("mintGamma(bytes32,uint16,uint64,uint64,bool,uint64)")]
    fn mint_gamma(
        handle: &mut impl PrecompileHandle,
        hotkey: H256,
        netuid: u16,
        amount: u64,
        min_amount_out: u64,
        has_daily_spend_cap: bool,
        daily_spend_cap: u64,
    ) -> EvmResult<()> {
        dispatch::<R>(
            handle,
            pallet_subtensor::Call::<R>::mint_gamma {
                hotkey: hotkey.0.into(),
                netuid: netuid.into(),
                amount: TaoBalance::from(amount),
                min_amount_out: GammaBalance::from(min_amount_out),
                daily_spend_cap: has_daily_spend_cap.then_some(GammaBalance::from(daily_spend_cap)),
            },
        )
    }

    #[precompile::public("mintGammaWithStake(bytes32,bytes32,uint16,uint64,uint64,bool,uint64)")]
    #[allow(clippy::too_many_arguments)]
    fn mint_gamma_with_stake(
        handle: &mut impl PrecompileHandle,
        origin_hotkey: H256,
        destination_hotkey: H256,
        netuid: u16,
        alpha_amount: u64,
        min_amount_out: u64,
        has_daily_spend_cap: bool,
        daily_spend_cap: u64,
    ) -> EvmResult<()> {
        dispatch::<R>(
            handle,
            pallet_subtensor::Call::<R>::mint_gamma_with_stake {
                origin_hotkey: origin_hotkey.0.into(),
                destination_hotkey: destination_hotkey.0.into(),
                netuid: netuid.into(),
                alpha_amount: AlphaBalance::from(alpha_amount),
                min_amount_out: GammaBalance::from(min_amount_out),
                daily_spend_cap: has_daily_spend_cap.then_some(GammaBalance::from(daily_spend_cap)),
            },
        )
    }

    #[precompile::public("moveGamma(bytes32,bytes32,uint16,uint64)")]
    fn move_gamma(
        handle: &mut impl PrecompileHandle,
        origin_hotkey: H256,
        destination_hotkey: H256,
        netuid: u16,
        amount: u64,
    ) -> EvmResult<()> {
        dispatch::<R>(
            handle,
            pallet_subtensor::Call::<R>::move_gamma {
                origin_hotkey: origin_hotkey.0.into(),
                destination_hotkey: destination_hotkey.0.into(),
                netuid: netuid.into(),
                amount: GammaBalance::from(amount),
            },
        )
    }

    #[precompile::public("closeGammaDeposit(bytes32,uint16)")]
    fn close_gamma_deposit(
        handle: &mut impl PrecompileHandle,
        hotkey: H256,
        netuid: u16,
    ) -> EvmResult<()> {
        dispatch::<R>(
            handle,
            pallet_subtensor::Call::<R>::close_gamma_deposit {
                hotkey: hotkey.0.into(),
                netuid: netuid.into(),
            },
        )
    }

    #[precompile::public("setGammaDepositDailySpendCap(bytes32,uint16,bool,uint64)")]
    fn set_gamma_deposit_daily_spend_cap(
        handle: &mut impl PrecompileHandle,
        hotkey: H256,
        netuid: u16,
        has_daily_spend_cap: bool,
        daily_spend_cap: u64,
    ) -> EvmResult<()> {
        dispatch::<R>(
            handle,
            pallet_subtensor::Call::<R>::set_gamma_deposit_daily_spend_cap {
                hotkey: hotkey.0.into(),
                netuid: netuid.into(),
                daily_spend_cap: has_daily_spend_cap.then_some(GammaBalance::from(daily_spend_cap)),
            },
        )
    }

    #[precompile::public("spendGamma(bytes32,uint16,uint64)")]
    fn spend_gamma(
        handle: &mut impl PrecompileHandle,
        service: H256,
        netuid: u16,
        amount: u64,
    ) -> EvmResult<()> {
        dispatch::<R>(
            handle,
            pallet_subtensor::Call::<R>::spend_gamma {
                service: service.0.into(),
                netuid: netuid.into(),
                amount: GammaBalance::from(amount),
            },
        )
    }

    #[precompile::public("depositGamma(bytes32,uint16,uint64,bool,uint64)")]
    fn deposit_gamma(
        handle: &mut impl PrecompileHandle,
        hotkey: H256,
        netuid: u16,
        amount: u64,
        has_daily_spend_cap: bool,
        daily_spend_cap: u64,
    ) -> EvmResult<()> {
        dispatch::<R>(
            handle,
            pallet_subtensor::Call::<R>::deposit_gamma {
                hotkey: hotkey.0.into(),
                netuid: netuid.into(),
                amount: GammaBalance::from(amount),
                daily_spend_cap: has_daily_spend_cap.then_some(GammaBalance::from(daily_spend_cap)),
            },
        )
    }

    #[precompile::public("withdrawGamma(bytes32,uint16,uint64)")]
    fn withdraw_gamma(
        handle: &mut impl PrecompileHandle,
        hotkey: H256,
        netuid: u16,
        amount: u64,
    ) -> EvmResult<()> {
        dispatch::<R>(
            handle,
            pallet_subtensor::Call::<R>::withdraw_gamma {
                hotkey: hotkey.0.into(),
                netuid: netuid.into(),
                amount: GammaBalance::from(amount),
            },
        )
    }

    #[precompile::public("transferGamma(bytes32,bool,bytes32,bool,bytes32,uint16,uint64)")]
    #[allow(clippy::too_many_arguments)]
    fn transfer_gamma(
        handle: &mut impl PrecompileHandle,
        destination_coldkey: H256,
        has_origin_hotkey: bool,
        origin_hotkey: H256,
        has_destination_hotkey: bool,
        destination_hotkey: H256,
        netuid: u16,
        amount: u64,
    ) -> EvmResult<()> {
        dispatch::<R>(
            handle,
            pallet_subtensor::Call::<R>::transfer_gamma {
                destination_coldkey: destination_coldkey.0.into(),
                origin_hotkey: has_origin_hotkey.then(|| origin_hotkey.0.into()),
                destination_hotkey: has_destination_hotkey.then(|| destination_hotkey.0.into()),
                netuid: netuid.into(),
                amount: GammaBalance::from(amount),
            },
        )
    }

    /// Sets the service of the caller's hotkey on `netuid`: the url where it describes its
    /// services. An empty url removes it.
    #[precompile::public("setService(uint16,bytes32,string)")]
    fn set_service(
        handle: &mut impl PrecompileHandle,
        netuid: u16,
        hotkey: H256,
        url: BoundedString<ConstU32<{ pallet_subtensor::MAX_SERVICE_URL_LEN }>>,
    ) -> EvmResult<()> {
        dispatch::<R>(
            handle,
            pallet_subtensor::Call::<R>::set_service {
                netuid: netuid.into(),
                hotkey: hotkey.0.into(),
                url: BoundedVec::truncate_from(url.into()),
            },
        )
    }

    /// The deposit at `hotkey` on `netuid` and what its hotkey can spend from it now, as
    /// `GammaRuntimeApi::get_gamma_deposit` returns it. `exists` is false when there is none.
    #[precompile::public("getGammaDeposit(uint16,bytes32)")]
    #[precompile::view]
    fn get_gamma_deposit(
        handle: &mut impl PrecompileHandle,
        netuid: u16,
        hotkey: H256,
    ) -> EvmResult<(bool, H256, u64, bool, u64, u64)> {
        // GammaDeposits + System::Number reads
        handle.record_db_reads::<R>(2)?;
        Ok(
            match pallet_subtensor::Pallet::<R>::get_gamma_deposit(
                NetUid::from(netuid),
                R::AccountId::from(hotkey.0),
            ) {
                Some(info) => {
                    let cap = info.deposit.daily_spend_cap.map(|cap| cap.cap.to_u64());
                    (
                        true,
                        H256::from(info.deposit.coldkey.into()),
                        info.deposit.balance.to_u64(),
                        cap.is_some(),
                        cap.unwrap_or_default(),
                        info.spendable.to_u64(),
                    )
                }
                None => (false, H256::zero(), 0, false, 0, 0),
            },
        )
    }

    /// The hotkeys holding `coldkey`'s deposits on `netuid`, at most 64.
    #[precompile::public("getGammaDepositHotkeys(uint16,bytes32)")]
    #[precompile::view]
    fn get_gamma_deposit_hotkeys(
        handle: &mut impl PrecompileHandle,
        netuid: u16,
        coldkey: H256,
    ) -> EvmResult<Vec<H256>> {
        handle.record_db_reads::<R>(1)?;
        Ok(pallet_subtensor::ColdkeyGammaHotkeys::<R>::get(
            NetUid::from(netuid),
            R::AccountId::from(coldkey.0),
        )
        .into_iter()
        .map(|hotkey| H256::from(hotkey.into()))
        .collect())
    }

    #[precompile::public("getGammaBalance(uint16,bytes32)")]
    #[precompile::view]
    fn get_gamma_balance(
        handle: &mut impl PrecompileHandle,
        netuid: u16,
        coldkey: H256,
    ) -> EvmResult<u64> {
        handle.record_db_reads::<R>(1)?;
        Ok(pallet_subtensor::GammaBalances::<R>::get(
            NetUid::from(netuid),
            R::AccountId::from(coldkey.0),
        )
        .to_u64())
    }

    #[precompile::public("getGammaSpent(uint16,bytes32,bytes32)")]
    #[precompile::view]
    fn get_gamma_spent(
        handle: &mut impl PrecompileHandle,
        netuid: u16,
        service: H256,
        hotkey: H256,
    ) -> EvmResult<u64> {
        handle.record_db_reads::<R>(1)?;
        Ok(pallet_subtensor::GammaSpent::<R>::get((
            NetUid::from(netuid),
            R::AccountId::from(service.0),
            R::AccountId::from(hotkey.0),
        ))
        .to_u64())
    }

    /// The url of `hotkey`'s service on `netuid`. `exists` is false when it has none.
    #[precompile::public("getService(uint16,bytes32)")]
    #[precompile::view]
    fn get_service(
        handle: &mut impl PrecompileHandle,
        netuid: u16,
        hotkey: H256,
    ) -> EvmResult<(bool, UnboundedBytes)> {
        handle.record_db_reads::<R>(1)?;
        let service = pallet_subtensor::Services::<R>::get(
            NetUid::from(netuid),
            R::AccountId::from(hotkey.0),
        );
        Ok((
            service.is_some(),
            UnboundedBytes::from(service.map_or_else(Vec::new, |service| service.url.into_inner())),
        ))
    }

    #[precompile::public("getGammaEnabled()")]
    #[precompile::view]
    fn get_gamma_enabled(handle: &mut impl PrecompileHandle) -> EvmResult<bool> {
        handle.record_db_reads::<R>(1)?;
        Ok(pallet_subtensor::GammaEnabled::<R>::get())
    }

    /// The alpha burned, TAO value and gamma `mintGamma` would mint for `amount` now, as
    /// `GammaRuntimeApi::sim_mint_gamma` returns them; fails with the error that stops it.
    #[precompile::public("simMintGamma(uint16,uint64)")]
    #[precompile::view]
    fn sim_mint_gamma(
        handle: &mut impl PrecompileHandle,
        netuid: u16,
        amount: u64,
    ) -> EvmResult<(u64, u64, u64)> {
        // The mint's weight, as the simulation runs its swap. The frame's gas first: a call
        // that cannot pay must not add to the transaction's weight.
        let weight = <R as pallet_subtensor::Config>::WeightInfo::mint_gamma();
        handle.record_cost(<R as pallet_evm::Config>::GasWeightMapping::weight_to_gas(
            weight,
        ))?;
        handle.record_external_cost(Some(weight.ref_time()), Some(weight.proof_size()), None)?;
        sim_result(pallet_subtensor::Pallet::<R>::sim_mint_gamma(
            NetUid::from(netuid),
            TaoBalance::from(amount),
        ))
    }

    /// `alphaAmount` and the TAO value and gamma `mintGammaWithStake` would mint for it now, as
    /// `GammaRuntimeApi::sim_mint_gamma_with_stake` returns them; fails with the error that
    /// stops it. It reads no stake.
    #[precompile::public("simMintGammaWithStake(uint16,uint64)")]
    #[precompile::view]
    fn sim_mint_gamma_with_stake(
        handle: &mut impl PrecompileHandle,
        netuid: u16,
        alpha_amount: u64,
    ) -> EvmResult<(u64, u64, u64)> {
        // NetworksAdded + SubtokenEnabled + GammaEnabled + SubnetGammaEnabled, the alpha price
        // (SubnetMechanism + SubnetAlphaIn + SubnetTAO + SwapBalancer), SubnetGammaPrice,
        // System::Number + TaoUsdPrice reads
        handle.record_db_reads::<R>(11)?;
        sim_result(pallet_subtensor::Pallet::<R>::sim_mint_gamma_with_stake(
            NetUid::from(netuid),
            AlphaBalance::from(alpha_amount),
        ))
    }
}

fn dispatch<R>(handle: &mut impl PrecompileHandle, call: pallet_subtensor::Call<R>) -> EvmResult<()>
where
    R: frame_system::Config
        + pallet_evm::Config
        + pallet_subtensor::Config
        + pallet_shield::Config
        + pallet_subtensor_proxy::Config,
    <R as frame_system::Config>::RuntimeCall: From<pallet_subtensor::Call<R>>
        + GetDispatchInfo
        + Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo>,
    <R as frame_system::Config>::RuntimeOrigin: From<RawOrigin<R::AccountId>> + Clone,
    <R as pallet_evm::Config>::AddressMapping: AddressMapping<R::AccountId>,
{
    let caller = handle.caller_account_id::<R>()?;
    handle.try_dispatch_runtime_call::<R, _>(call, RawOrigin::Signed(caller))
}

fn sim_result(
    result: Result<(AlphaBalance, TaoBalance, GammaBalance), DispatchError>,
) -> EvmResult<(u64, u64, u64)> {
    let (alpha, value, gamma) = result.map_err(|error| PrecompileFailure::Error {
        exit_status: ExitError::Other(Into::<&'static str>::into(error).into()),
    })?;
    Ok((alpha.to_u64(), value.to_u64(), gamma.to_u64()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use crate::mock::{
        AccountId, Runtime, addr_from_index, execute_precompile, fund_account, mapped_account,
        new_test_ext, precompiles, selector_u32,
    };
    use crate::registry::Bytes4;
    use crate::{PrecompileRegistry, Precompiles};
    use frame_support::weights::Weight;
    use pallet_admin_utils::{PrecompileEnable, PrecompileEnum};
    use pallet_evm::Runner;
    use precompile_utils::prelude::{Address, RuntimeHelper, UnboundedString};
    use precompile_utils::solidity::encode_with_selector;
    use precompile_utils::testing::PrecompileTesterExt;
    use sp_core::{H160, U256};
    use substrate_fixed::types::U64F64;
    use subtensor_swap_interface::SwapHandler;

    const NETUID_U16: u16 = 1;
    const TAO: u64 = 1_000_000_000;
    // 400 gamma per TAO: 400 US dollars.
    const TAO_USD_PRICE: u64 = 400 * TAO;

    fn gamma_subnet() -> NetUid {
        let netuid = NetUid::from(NETUID_U16);
        pallet_subtensor::Pallet::<Runtime>::init_new_network(netuid, 100);
        pallet_subtensor::SubtokenEnabled::<Runtime>::insert(netuid, true);
        pallet_subtensor::SubnetMechanism::<Runtime>::insert(netuid, 1);
        pallet_subtensor::SubnetTAO::<Runtime>::insert(netuid, TaoBalance::from(1_000 * TAO));
        pallet_subtensor::SubnetAlphaIn::<Runtime>::insert(netuid, AlphaBalance::from(1_000 * TAO));
        pallet_subtensor::GammaEnabled::<Runtime>::put(true);
        pallet_subtensor::SubnetGammaEnabled::<Runtime>::insert(netuid, true);
        pallet_subtensor::TaoUsdPrice::<Runtime>::put(pallet_subtensor::TaoUsdPriceState {
            accepted: TAO_USD_PRICE,
            feed: TAO_USD_PRICE,
            fed_at: pallet_subtensor::Pallet::<Runtime>::get_current_block_as_u64(),
        });
        let spot: U64F64 =
            <Runtime as pallet_subtensor::Config>::SwapInterface::current_alpha_price(netuid);
        pallet_subtensor::SubnetGammaPrice::<Runtime>::insert(netuid, spot);
        netuid
    }

    fn key(byte: u8) -> AccountId {
        AccountId::from([byte; 32])
    }

    fn h256(account: &AccountId) -> H256 {
        H256::from_slice(account.as_ref())
    }

    fn gamma() -> H160 {
        addr_from_index(GammaPrecompile::<Runtime>::INDEX)
    }

    fn call(caller: H160, input: Vec<u8>) {
        precompiles::<GammaPrecompile<Runtime>>()
            .prepare_test(caller, gamma(), input)
            .execute_returns(());
    }

    /// The gamma a mint of `amount` TAO gives now.
    fn sim_mint(amount: u64) -> u64 {
        pallet_subtensor::Pallet::<Runtime>::sim_mint_gamma(
            NetUid::from(NETUID_U16),
            TaoBalance::from(amount),
        )
        .unwrap()
        .2
        .to_u64()
    }

    fn refused(caller: H160, input: Vec<u8>, error: &str) {
        precompiles::<GammaPrecompile<Runtime>>()
            .prepare_test(caller, gamma(), input)
            .execute_error(ExitError::Other(
                format!("dispatch execution failed: {error}").into(),
            ));
    }

    fn mint(hotkey: &AccountId, amount: u64, cap: Option<u64>) -> Vec<u8> {
        encode_with_selector(
            selector_u32("mintGamma(bytes32,uint16,uint64,uint64,bool,uint64)"),
            (
                h256(hotkey),
                NETUID_U16,
                amount,
                0_u64,
                cap.is_some(),
                cap.unwrap_or_default(),
            ),
        )
    }

    fn deposit(hotkey: &AccountId) -> Option<pallet_subtensor::GammaDeposit<AccountId>> {
        pallet_subtensor::GammaDeposits::<Runtime>::get(NetUid::from(NETUID_U16), hotkey)
    }

    fn cap(hotkey: &AccountId) -> Option<u64> {
        deposit(hotkey)?.daily_spend_cap.map(|cap| cap.cap.to_u64())
    }

    fn stake(hotkey: &AccountId, coldkey: &AccountId, netuid: NetUid) -> u64 {
        pallet_subtensor::Pallet::<Runtime>::get_stake_for_hotkey_and_coldkey_on_subnet(
            hotkey, coldkey, netuid,
        )
        .to_u64()
    }

    fn balance(coldkey: &AccountId) -> u64 {
        pallet_subtensor::GammaBalances::<Runtime>::get(NetUid::from(NETUID_U16), coldkey).to_u64()
    }

    #[test]
    fn gamma_calls_dispatch_as_the_callers_mapped_account() {
        new_test_ext().execute_with(|| {
            gamma_subnet();
            let caller = addr_from_index(0x6001);
            let coldkey = mapped_account(caller);
            let (api_key, other_key, receiver) = (key(0x61), key(0x62), key(0x63));
            fund_account(&coldkey, 10 * TAO);

            // A mint credits what its simulation quotes, and a call taking up to an amount takes
            // what the source holds.
            let minted = sim_mint(TAO);
            assert!(minted > 0);
            call(caller, mint(&api_key, TAO, None));
            assert_eq!(deposit(&api_key).unwrap().balance.to_u64(), minted);
            call(
                caller,
                encode_with_selector(
                    selector_u32("withdrawGamma(bytes32,uint16,uint64)"),
                    (h256(&api_key), NETUID_U16, u64::MAX),
                ),
            );
            assert_eq!((deposit(&api_key), balance(&coldkey)), (None, minted));

            call(
                caller,
                encode_with_selector(
                    selector_u32("depositGamma(bytes32,uint16,uint64,bool,uint64)"),
                    (h256(&api_key), NETUID_U16, u64::MAX, false, 0_u64),
                ),
            );
            assert_eq!(balance(&coldkey), 0);
            let opened = deposit(&api_key).expect("deposit opened");
            assert_eq!(
                (opened.coldkey.clone(), opened.balance.to_u64()),
                (coldkey.clone(), minted)
            );
            assert_eq!(opened.daily_spend_cap, None);

            // A move between two deposits with no cap, there and back.
            let moved = |origin: &AccountId, destination: &AccountId, amount: u64| {
                encode_with_selector(
                    selector_u32("moveGamma(bytes32,bytes32,uint16,uint64)"),
                    (h256(origin), h256(destination), NETUID_U16, amount),
                )
            };
            call(caller, moved(&api_key, &other_key, minted / 2));
            call(caller, moved(&other_key, &api_key, u64::MAX));
            assert_eq!(deposit(&other_key), None);
            assert_eq!(deposit(&api_key).unwrap().balance.to_u64(), minted);

            call(
                caller,
                encode_with_selector(
                    selector_u32("setGammaDepositDailySpendCap(bytes32,uint16,bool,uint64)"),
                    (h256(&api_key), NETUID_U16, true, TAO),
                ),
            );
            assert_eq!(cap(&api_key), Some(TAO));

            call(caller, moved(&api_key, &other_key, minted));
            assert_eq!(deposit(&api_key), None);
            assert_eq!(deposit(&other_key).unwrap().balance.to_u64(), minted);
            assert_eq!(cap(&other_key), Some(TAO));

            call(
                caller,
                encode_with_selector(
                    selector_u32("withdrawGamma(bytes32,uint16,uint64)"),
                    (h256(&other_key), NETUID_U16, minted),
                ),
            );
            assert_eq!((deposit(&other_key), balance(&coldkey)), (None, minted));

            call(
                caller,
                encode_with_selector(
                    selector_u32("transferGamma(bytes32,bool,bytes32,bool,bytes32,uint16,uint64)"),
                    (
                        h256(&receiver),
                        false,
                        h256(&api_key),
                        false,
                        h256(&other_key),
                        NETUID_U16,
                        minted,
                    ),
                ),
            );
            assert_eq!((balance(&coldkey), balance(&receiver)), (0, minted));

            // A mint and a deposit open a deposit with the cap given.
            call(caller, mint(&api_key, TAO, Some(TAO)));
            assert_eq!(cap(&api_key), Some(TAO));
            call(
                caller,
                encode_with_selector(
                    selector_u32("withdrawGamma(bytes32,uint16,uint64)"),
                    (h256(&api_key), NETUID_U16, u64::MAX),
                ),
            );
            call(
                caller,
                encode_with_selector(
                    selector_u32("depositGamma(bytes32,uint16,uint64,bool,uint64)"),
                    (h256(&api_key), NETUID_U16, TAO, true, 2 * TAO),
                ),
            );
            assert_eq!(cap(&api_key), Some(2 * TAO));

            // A transfer from a deposit to a deposit it opens for the receiver.
            call(
                caller,
                encode_with_selector(
                    selector_u32("transferGamma(bytes32,bool,bytes32,bool,bytes32,uint16,uint64)"),
                    (
                        h256(&receiver),
                        true,
                        h256(&api_key),
                        true,
                        h256(&other_key),
                        NETUID_U16,
                        TAO,
                    ),
                ),
            );
            let sent = deposit(&other_key).expect("deposit opened");
            assert_eq!(
                (deposit(&api_key), sent.coldkey, sent.balance.to_u64()),
                (None, receiver, TAO)
            );
        });
    }

    #[test]
    fn a_spend_is_signed_by_the_caller_as_its_deposits_hotkey() {
        new_test_ext().execute_with(|| {
            let netuid = gamma_subnet();
            let caller = addr_from_index(0x6002);
            let hotkey = mapped_account(caller);
            let service = key(0x64);
            pallet_subtensor::Services::<Runtime>::insert(
                netuid,
                &service,
                pallet_subtensor::ServiceInfo {
                    url: BoundedVec::truncate_from(b"https://service.example".to_vec()),
                },
            );
            fund_account(&hotkey, 10 * TAO);
            // The caller mints to a deposit at its own mapped account, then spends as its hotkey.
            let held = sim_mint(TAO);
            call(caller, mint(&hotkey, TAO, None));

            call(
                caller,
                encode_with_selector(
                    selector_u32("spendGamma(bytes32,uint16,uint64)"),
                    (h256(&service), NETUID_U16, TAO / 2),
                ),
            );
            assert_eq!(
                pallet_subtensor::GammaSpent::<Runtime>::get((netuid, &service, &hotkey)).to_u64(),
                TAO / 2
            );
            assert_eq!(deposit(&hotkey).unwrap().balance.to_u64(), held - TAO / 2);

            precompiles::<GammaPrecompile<Runtime>>()
                .prepare_test(
                    caller,
                    gamma(),
                    encode_with_selector(
                        selector_u32("getGammaSpent(uint16,bytes32,bytes32)"),
                        (NETUID_U16, h256(&service), h256(&hotkey)),
                    ),
                )
                .with_static_call(true)
                .execute_returns(TAO / 2);

            // A deposit closes only once it is empty.
            let close = encode_with_selector(
                selector_u32("closeGammaDeposit(bytes32,uint16)"),
                (h256(&hotkey), NETUID_U16),
            );
            refused(caller, close.clone(), "GammaDepositNotEmpty");
            call(
                caller,
                encode_with_selector(
                    selector_u32("spendGamma(bytes32,uint16,uint64)"),
                    (h256(&service), NETUID_U16, held - TAO / 2),
                ),
            );
            call(caller, close);
            assert_eq!(deposit(&hotkey), None);
        });
    }

    #[test]
    fn a_mint_with_stake_burns_the_callers_stake() {
        new_test_ext().execute_with(|| {
            let netuid = gamma_subnet();
            let caller = addr_from_index(0x6003);
            let coldkey = mapped_account(caller);
            let validator = key(0x65);
            let api_key = key(0x66);
            pallet_subtensor::Owner::<Runtime>::insert(&validator, &validator);
            fund_account(&coldkey, 10 * TAO);
            pallet_subtensor::Pallet::<Runtime>::add_stake(
                RawOrigin::Signed(coldkey.clone()).into(),
                validator.clone(),
                netuid,
                TaoBalance::from(5 * TAO),
            )
            .unwrap();
            let staked = stake(&validator, &coldkey, netuid);
            let credited = pallet_subtensor::Pallet::<Runtime>::sim_mint_gamma_with_stake(
                netuid,
                AlphaBalance::from(TAO),
            )
            .unwrap()
            .2
            .to_u64();

            call(
                caller,
                encode_with_selector(
                    selector_u32(
                        "mintGammaWithStake(bytes32,bytes32,uint16,uint64,uint64,bool,uint64)",
                    ),
                    (
                        h256(&validator),
                        h256(&api_key),
                        NETUID_U16,
                        TAO,
                        0_u64,
                        false,
                        0_u64,
                    ),
                ),
            );
            assert_eq!(stake(&validator, &coldkey, netuid), staked - TAO);
            let opened = deposit(&api_key).unwrap();
            assert_eq!(
                (opened.coldkey, opened.balance.to_u64()),
                (coldkey, credited)
            );
        });
    }

    #[test]
    fn a_contract_mints_for_a_user_and_a_refused_transfer_undoes_the_mint() {
        new_test_ext().execute_with(|| {
            gamma_subnet();
            let caller = addr_from_index(0x6009);
            let contract = addr_from_index(0x600a);
            let funds = mapped_account(contract);
            let (user, user_key, pool_key) = (key(0x6a), key(0x6b), key(0x6d));
            fund_account(&mapped_account(caller), TAO);
            fund_account(&funds, 10 * TAO);
            // Copies its calldata, a 196-byte mint and a 228-byte transfer, and calls the
            // precompile with each in turn, reverting if either fails.
            let code = hex::decode(concat!(
                "366000600037",
                "6000600060c4600060006108145af115602d57",
                "6000600060e460c460006108145af115602d5700",
                "5b60006000fd",
            ))
            .unwrap();
            pallet_evm::AccountCodes::<Runtime>::insert(contract, code);
            let mint_then_send = || {
                let gamma = sim_mint(TAO);
                let mut input = mint(&pool_key, TAO, None);
                input.extend(encode_with_selector(
                    selector_u32("transferGamma(bytes32,bool,bytes32,bool,bytes32,uint16,uint64)"),
                    (
                        h256(&user),
                        true,
                        h256(&pool_key),
                        true,
                        h256(&user_key),
                        NETUID_U16,
                        gamma,
                    ),
                ));
                let result = <Runtime as pallet_evm::Config>::Runner::call(
                    caller,
                    contract,
                    input,
                    U256::zero(),
                    50_000_000,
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
                .unwrap();
                (result.exit_reason, gamma)
            };

            // The user's hotkey belongs to another coldkey, so the transfer is refused and the
            // revert takes back the mint and its TAO.
            pallet_subtensor::Owner::<Runtime>::insert(&user_key, key(0x6c));
            let (exit, _) = mint_then_send();
            assert!(exit.is_revert(), "{exit:?}");
            assert_eq!((deposit(&pool_key), deposit(&user_key)), (None, None));
            assert_eq!(
                pallet_balances::Pallet::<Runtime>::free_balance(&funds),
                TaoBalance::from(10 * TAO)
            );

            // Once the user owns it, the deposit opens for the user with the minted gamma.
            pallet_subtensor::Owner::<Runtime>::insert(&user_key, &user);
            let (exit, gamma) = mint_then_send();
            assert!(exit.is_succeed(), "{exit:?}");
            let opened = deposit(&user_key).unwrap();
            assert_eq!((opened.coldkey, opened.balance.to_u64()), (user, gamma));
            assert_eq!(deposit(&pool_key), None);
        });
    }

    #[test]
    fn a_refused_call_fails_and_changes_nothing() {
        new_test_ext().execute_with(|| {
            gamma_subnet();
            let caller = addr_from_index(0x6004);
            let coldkey = mapped_account(caller);
            let api_key = key(0x67);
            fund_account(&coldkey, 10 * TAO);

            refused(
                caller,
                encode_with_selector(
                    selector_u32("mintGamma(bytes32,uint16,uint64,uint64,bool,uint64)"),
                    (h256(&api_key), NETUID_U16, TAO, u64::MAX, false, 0_u64),
                ),
                "SlippageTooHigh",
            );
            refused(
                caller,
                encode_with_selector(
                    selector_u32("withdrawGamma(bytes32,uint16,uint64)"),
                    (h256(&api_key), NETUID_U16, TAO),
                ),
                "GammaDepositDoesNotExist",
            );
            assert_eq!((balance(&coldkey), deposit(&api_key)), (0, None));
            assert_eq!(
                pallet_balances::Pallet::<Runtime>::free_balance(&coldkey),
                TaoBalance::from(10 * TAO)
            );
        });
    }

    #[test]
    fn a_move_under_a_looser_cap_and_a_transfer_to_the_caller_are_refused() {
        new_test_ext().execute_with(|| {
            gamma_subnet();
            let caller = addr_from_index(0x600d);
            let coldkey = mapped_account(caller);
            let (capped, uncapped) = (key(0x6e), key(0x6f));
            fund_account(&coldkey, 10 * TAO);
            call(caller, mint(&capped, TAO, Some(TAO)));
            call(caller, mint(&uncapped, TAO, None));
            let held = deposit(&capped).unwrap().balance.to_u64();

            refused(
                caller,
                encode_with_selector(
                    selector_u32("moveGamma(bytes32,bytes32,uint16,uint64)"),
                    (h256(&capped), h256(&uncapped), NETUID_U16, u64::MAX),
                ),
                "GammaDepositDailySpendCapMismatch",
            );
            refused(
                caller,
                encode_with_selector(
                    selector_u32("transferGamma(bytes32,bool,bytes32,bool,bytes32,uint16,uint64)"),
                    (
                        h256(&coldkey),
                        true,
                        h256(&capped),
                        false,
                        h256(&uncapped),
                        NETUID_U16,
                        held,
                    ),
                ),
                "InvalidValue",
            );
            assert_eq!(deposit(&capped).unwrap().balance.to_u64(), held);
        });
    }

    #[test]
    fn views_read_deposits_balances_and_report_missing_state() {
        new_test_ext().execute_with(|| {
            gamma_subnet();
            let caller = addr_from_index(0x6005);
            let coldkey = mapped_account(caller);
            let api_key = key(0x68);
            let gamma_precompiles = precompiles::<GammaPrecompile<Runtime>>();
            let read = |input: Vec<u8>| {
                gamma_precompiles
                    .prepare_test(caller, gamma(), input)
                    .with_static_call(true)
            };
            let deposit_view = || {
                encode_with_selector(
                    selector_u32("getGammaDeposit(uint16,bytes32)"),
                    (NETUID_U16, h256(&api_key)),
                )
            };
            let hotkeys_view = || {
                encode_with_selector(
                    selector_u32("getGammaDepositHotkeys(uint16,bytes32)"),
                    (NETUID_U16, h256(&coldkey)),
                )
            };

            read(deposit_view()).execute_returns((false, H256::zero(), 0_u64, false, 0_u64, 0_u64));
            read(hotkeys_view()).execute_returns(Vec::<H256>::new());
            read(encode_with_selector(
                selector_u32("getGammaBalance(uint16,bytes32)"),
                (NETUID_U16, h256(&coldkey)),
            ))
            .execute_returns(0_u64);
            read(encode_with_selector(selector_u32("getGammaEnabled()"), ())).execute_returns(true);

            fund_account(&coldkey, 10 * TAO);
            call(caller, mint(&api_key, TAO, Some(TAO)));
            let held = deposit(&api_key).unwrap().balance.to_u64();
            read(deposit_view())
                .expect_cost(RuntimeHelper::<Runtime>::db_read_gas_cost().saturating_mul(2))
                .execute_returns((true, h256(&coldkey), held, true, TAO, TAO));
            read(hotkeys_view()).execute_returns(vec![h256(&api_key)]);

            pallet_subtensor::GammaBalances::<Runtime>::insert(
                NetUid::from(NETUID_U16),
                &coldkey,
                GammaBalance::from(TAO),
            );
            read(encode_with_selector(
                selector_u32("getGammaBalance(uint16,bytes32)"),
                (NETUID_U16, h256(&coldkey)),
            ))
            .execute_returns(TAO);
            pallet_subtensor::GammaEnabled::<Runtime>::put(false);
            read(encode_with_selector(selector_u32("getGammaEnabled()"), ()))
                .execute_returns(false);
        });
    }

    #[test]
    fn root_disables_and_reenables_the_precompile() {
        new_test_ext().execute_with(|| {
            let caller = addr_from_index(0x6009);
            let enabled = selector_u32("getGammaEnabled()");
            let all = Precompiles::<Runtime>::new();

            PrecompileEnable::<Runtime>::insert(PrecompileEnum::Gamma, false);
            let refused = execute_precompile(
                &all,
                gamma(),
                caller,
                encode_with_selector(enabled, ()),
                U256::zero(),
            );
            assert!(matches!(refused, Some(Err(_))));
            all.prepare_test(
                caller,
                addr_from_index(PrecompileRegistry::<Runtime>::INDEX),
                encode_with_selector(
                    selector_u32("getPrecompileStatus(address,bytes4)"),
                    (Address(gamma()), Bytes4::default()),
                ),
            )
            .with_static_call(true)
            // (isDeprecated, isDisabled, newPrecompile, newSelector, message)
            .execute_returns(((
                false,
                true,
                Address(H160::zero()),
                Bytes4::default(),
                UnboundedString::default(),
            ),));

            PrecompileEnable::<Runtime>::insert(PrecompileEnum::Gamma, true);
            all.prepare_test(caller, gamma(), encode_with_selector(enabled, ()))
                .with_static_call(true)
                .execute_returns(false);
        });
    }

    #[test]
    fn the_subnet_owner_sets_and_removes_its_service() {
        new_test_ext().execute_with(|| {
            let netuid = gamma_subnet();
            let caller = addr_from_index(0x6007);
            let owner = mapped_account(caller);
            let hotkey = key(0x69);
            fund_account(&owner, TAO);
            pallet_subtensor::SubnetOwner::<Runtime>::insert(netuid, &owner);
            pallet_subtensor::SubnetOwnerHotkey::<Runtime>::insert(netuid, &hotkey);
            pallet_subtensor::Owner::<Runtime>::insert(&hotkey, &owner);
            pallet_subtensor::Pallet::<Runtime>::append_neuron(netuid, &hotkey, 0);
            let set = |url: &[u8]| {
                encode_with_selector(
                    selector_u32("setService(uint16,bytes32,string)"),
                    (
                        NETUID_U16,
                        h256(&hotkey),
                        BoundedString::<ConstU32<{ pallet_subtensor::MAX_SERVICE_URL_LEN }>>::from(
                            url,
                        ),
                    ),
                )
            };
            let get = |exists: bool, url: &[u8]| {
                precompiles::<GammaPrecompile<Runtime>>()
                    .prepare_test(
                        caller,
                        gamma(),
                        encode_with_selector(
                            selector_u32("getService(uint16,bytes32)"),
                            (NETUID_U16, h256(&hotkey)),
                        ),
                    )
                    .with_static_call(true)
                    .expect_cost(RuntimeHelper::<Runtime>::db_read_gas_cost())
                    .execute_returns((exists, UnboundedBytes::from(url)));
            };

            call(caller, set(b"https://service.example"));
            get(true, b"https://service.example");
            call(caller, set(&[0xff]));
            get(true, &[0xff]);
            refused(
                addr_from_index(0x6008),
                set(b"https://other.example"),
                "NonAssociatedColdKey",
            );
            call(caller, set(b""));
            get(false, b"");
        });
    }

    #[test]
    fn sims_match_the_runtime_api_and_fail_with_its_error() {
        new_test_ext().execute_with(|| {
            let netuid = gamma_subnet();
            let caller = addr_from_index(0x6006);
            let mint_gas = <Runtime as pallet_evm::Config>::GasWeightMapping::weight_to_gas(
                <Runtime as pallet_subtensor::Config>::WeightInfo::mint_gamma(),
            );
            let sim = |amount: u64| {
                encode_with_selector(
                    selector_u32("simMintGamma(uint16,uint64)"),
                    (NETUID_U16, amount),
                )
            };
            let (alpha, value, minted) =
                pallet_subtensor::Pallet::<Runtime>::sim_mint_gamma(netuid, TaoBalance::from(TAO))
                    .unwrap();
            precompiles::<GammaPrecompile<Runtime>>()
                .prepare_test(caller, gamma(), sim(TAO))
                .with_static_call(true)
                .expect_cost(mint_gas)
                .execute_returns((alpha.to_u64(), value.to_u64(), minted.to_u64()));

            let (alpha, value, minted) =
                pallet_subtensor::Pallet::<Runtime>::sim_mint_gamma_with_stake(
                    netuid,
                    AlphaBalance::from(TAO),
                )
                .unwrap();
            precompiles::<GammaPrecompile<Runtime>>()
                .prepare_test(
                    caller,
                    gamma(),
                    encode_with_selector(
                        selector_u32("simMintGammaWithStake(uint16,uint64)"),
                        (NETUID_U16, TAO),
                    ),
                )
                .with_static_call(true)
                .expect_cost(RuntimeHelper::<Runtime>::db_read_gas_cost().saturating_mul(11))
                .execute_returns((alpha.to_u64(), value.to_u64(), minted.to_u64()));

            pallet_subtensor::SubnetGammaEnabled::<Runtime>::insert(netuid, false);
            precompiles::<GammaPrecompile<Runtime>>()
                .prepare_test(caller, gamma(), sim(TAO))
                .with_static_call(true)
                .execute_error(ExitError::Other("GammaDisabled".into()));
        });
    }

    #[test]
    fn a_sim_short_of_gas_adds_no_weight_to_the_transaction() {
        new_test_ext().execute_with(|| {
            gamma_subnet();
            let caller = addr_from_index(0x600b);
            let contract = addr_from_index(0x600c);
            fund_account(&mapped_account(caller), TAO);
            let weight = <Runtime as pallet_subtensor::Config>::WeightInfo::mint_gamma();
            let stipend =
                <Runtime as pallet_evm::Config>::GasWeightMapping::weight_to_gas(weight) / 2;
            // Copies its calldata and calls the precompile with it on half the gas a sim costs.
            let code = hex::decode(format!(
                "3660006000376000600036600061081463{stipend:08x}fa5000"
            ))
            .unwrap();
            pallet_evm::AccountCodes::<Runtime>::insert(contract, code);
            let result = <Runtime as pallet_evm::Config>::Runner::call(
                caller,
                contract,
                encode_with_selector(
                    selector_u32("simMintGamma(uint16,uint64)"),
                    (NETUID_U16, TAO),
                ),
                U256::zero(),
                50_000_000,
                None,
                None,
                None,
                vec![],
                vec![],
                false,
                false,
                Some(Weight::from_parts(u64::MAX, 0)),
                None,
                <Runtime as pallet_evm::Config>::config(),
            )
            .unwrap();
            assert!(result.exit_reason.is_succeed(), "{:?}", result.exit_reason);
            let recorded = result.weight_info.and_then(|info| info.ref_time_usage);
            assert!(recorded.unwrap() < weight.ref_time(), "{recorded:?}");
        });
    }
}
