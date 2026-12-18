use crate::weights::WeightInfo as _;
use crate::{
    Call, CheckColdkeySwap, CheckDelegateTake, CheckEvmKeyAssociation, CheckRateLimits,
    CheckServingEndpoints, CheckWeights, Config, Error, Pallet, guards::applicable_call,
};
use codec::{Decode, DecodeWithMemTracking, Encode};
use frame_support::{
    dispatch::{DispatchExtension, DispatchInfo, GetDispatchInfo, Pays, PostDispatchInfo},
    ensure,
    traits::{Get, IsSubType, IsType, OriginTrait},
    weights::Weight,
};
use pallet_commitments::CanCommit;
use pallet_subtensor_proxy as pallet_proxy;
use pallet_subtensor_utility as pallet_utility;
use scale_info::TypeInfo;
use sp_runtime::traits::{
    DispatchInfoOf, Dispatchable, Implication, StaticLookup, TransactionExtension, ValidateResult,
    Zero,
};
use sp_runtime::{
    impl_tx_ext_default,
    transaction_validity::{TransactionSource, TransactionValidityError, ValidTransaction},
};
use sp_std::{marker::PhantomData, vec::Vec};
use subtensor_macros::freeze_struct;
use subtensor_runtime_common::{CustomTransactionError, Token};

type CallOf<T> = <T as frame_system::Config>::RuntimeCall;
type OriginOf<T> = <T as frame_system::Config>::RuntimeOrigin;
type LookupOf<T> = <T as frame_system::Config>::Lookup;
type CommitmentPolicy<T> = <T as pallet_commitments::Config>::CanCommit;

#[allow(deprecated)]
impl<T: Config> From<Error<T>> for CustomTransactionError {
    fn from(error: Error<T>) -> Self {
        match error {
            Error::<T>::AmountTooLow | Error::<T>::NotEnoughStakeToSetWeights => {
                Self::StakeAmountTooLow
            }
            Error::<T>::SubnetNotExists => Self::SubnetNotExists,
            Error::<T>::NotEnoughBalanceToStake => Self::BalanceTooLow,
            Error::<T>::HotKeyAccountNotExists => Self::HotkeyAccountDoesntExist,
            Error::<T>::NotEnoughStakeToWithdraw => Self::NotEnoughStakeToWithdraw,
            Error::<T>::InsufficientLiquidity => Self::InsufficientLiquidity,
            Error::<T>::SlippageTooHigh => Self::SlippageTooHigh,
            Error::<T>::TransferDisallowed => Self::TransferDisallowed,
            Error::<T>::HotKeyNotRegisteredInNetwork => Self::HotKeyNotRegisteredInNetwork,
            Error::<T>::InvalidIpAddress => Self::InvalidIpAddress,
            Error::<T>::ServingRateLimitExceeded => Self::ServingRateLimitExceeded,
            Error::<T>::InvalidPort => Self::InvalidPort,
            Error::<T>::NonAssociatedColdKey => Self::NonAssociatedColdKey,
            Error::<T>::DelegateTakeTooLow => Self::DelegateTakeTooLow,
            Error::<T>::DelegateTakeTooHigh => Self::DelegateTakeTooHigh,
            Error::<T>::InputLengthsUnequal => Self::InputLengthsUnequal,
            Error::<T>::NoWeightsCommitFound => Self::CommitNotFound,
            Error::<T>::RevealTooEarly => Self::CommitBlockNotInRevealRange,
            Error::<T>::InvalidRevealRound => Self::InvalidRevealRound,
            Error::<T>::CommittingWeightsTooFast
            | Error::<T>::SettingWeightsTooFast
            | Error::<T>::NetworkTxRateLimitExceeded => Self::RateLimitExceeded,
            Error::<T>::HotKeyNotRegisteredInSubNet => Self::UidNotFound,
            Error::<T>::EvmKeyAssociateRateLimitExceeded => Self::EvmKeyAssociateRateLimitExceeded,
            Error::<T>::ColdkeySwapAnnounced => Self::ColdkeyInSwapSchedule,
            Error::<T>::ColdkeySwapDisputed => Self::ColdkeySwapDisputed,
            _ => Self::BadRequest,
        }
    }
}

#[freeze_struct("2e02eb32e5cb25d3")]
#[derive(Default, Encode, Decode, DecodeWithMemTracking, Clone, Eq, PartialEq, TypeInfo)]
pub struct SubtensorTransactionExtension<T: Config + Send + Sync + TypeInfo>(pub PhantomData<T>);

impl<T: Config + Send + Sync + TypeInfo> sp_std::fmt::Debug for SubtensorTransactionExtension<T> {
    fn fmt(&self, f: &mut sp_std::fmt::Formatter) -> sp_std::fmt::Result {
        write!(f, "SubtensorTransactionExtension")
    }
}

impl<T: Config + Send + Sync + TypeInfo> SubtensorTransactionExtension<T> {
    pub fn new() -> Self {
        Self(Default::default())
    }

    fn check(origin: &OriginOf<T>, call: &CallOf<T>) -> Result<(), Error<T>>
    where
        T: pallet_commitments::Config
            + pallet_proxy::Config
            + pallet_shield::Config
            + pallet_utility::Config,
        CallOf<T>: Dispatchable<RuntimeOrigin = OriginOf<T>>
            + IsSubType<Call<T>>
            + IsSubType<pallet_commitments::Call<T>>
            + IsSubType<pallet_proxy::Call<T>>
            + IsSubType<pallet_utility::Call<T>>
            + IsSubType<pallet_shield::Call<T>>,
        OriginOf<T>: OriginTrait<AccountId = T::AccountId>,
        CommitmentPolicy<T>: CanCommit<T::AccountId, Error = Error<T>>,
    {
        let Some(who) = origin.as_signer() else {
            return Ok(());
        };

        CheckColdkeySwap::<T>::check(who, call)?;
        Self::check_basket_calls(who, call)?;
        Self::check_call_guards(who, call)
    }

    /// The per-call checks for `call` dispatched as `who`, other than the coldkey-swap gate.
    fn check_call_guards(who: &T::AccountId, call: &CallOf<T>) -> Result<(), Error<T>>
    where
        T: pallet_commitments::Config,
        CallOf<T>: Dispatchable<RuntimeOrigin = OriginOf<T>>
            + IsSubType<Call<T>>
            + IsSubType<pallet_commitments::Call<T>>,
        CommitmentPolicy<T>: CanCommit<T::AccountId, Error = Error<T>>,
    {
        if let Some(Call::pow_register {
            netuid,
            work_block,
            nonce,
            work,
            hotkey,
        }) = call.is_sub_type()
        {
            Pallet::<T>::check_pow_registration(who, *netuid, *work_block, *nonce, work, hotkey)?;
        }

        if let Some(Call::spend_gamma {
            service,
            netuid,
            amount,
        }) = call.is_sub_type()
        {
            Pallet::<T>::gamma_deposit_after_spend(*netuid, who, service, *amount)?;
        }

        let commitment_call: Option<&pallet_commitments::Call<T>> = call.is_sub_type();
        if let Some(pallet_commitments::Call::set_commitment { netuid, info }) = commitment_call {
            CommitmentPolicy::<T>::validate(*netuid, who)?;
            pallet_commitments::Pallet::<T>::validate_set_commitment(*netuid, who, info).map_err(
                |err| {
                    if err == pallet_commitments::Error::<T>::SpaceLimitExceeded.into() {
                        Error::<T>::NetworkTxRateLimitExceeded
                    } else {
                        Error::<T>::InvalidValue
                    }
                },
            )?;
        }

        if let Some(call) = applicable_call(call, CheckWeights::<T>::applies_to) {
            CheckWeights::<T>::check(who, call)?;
        }
        if let Some(call) = applicable_call(call, CheckRateLimits::<T>::applies_to) {
            CheckRateLimits::<T>::check(who, call)?;
        }
        if let Some(call) = applicable_call(call, CheckDelegateTake::<T>::applies_to) {
            CheckDelegateTake::<T>::check(who, call)?;
        }
        if let Some(call) = applicable_call(call, CheckServingEndpoints::<T>::applies_to) {
            CheckServingEndpoints::<T>::check(who, call)?;
        }
        if let Some(call) = applicable_call(call, CheckEvmKeyAssociation::<T>::applies_to) {
            CheckEvmKeyAssociation::<T>::check(who, call)?;
        }

        Ok(())
    }

    /// Validate the calls a fee-free wrapper dispatches.
    ///
    /// `Proxy::proxy` and the `Utility` batches are fee-free when every call they dispatch is
    /// (weight calls are `Pays::No`), but transaction extensions only see the outer call. Without
    /// this walk, a wrapped call that is certain to fail at dispatch would be included for free.
    /// Each dispatched call must pass the runtime's base call filter and the checks it would face
    /// as the outer call of the account it dispatches as, every proxy hop must resolve to a
    /// zero-delay delegation whose type (and every outer hop's type) admits the dispatched calls,
    /// and no two calls may share a pool tag (PoW solution, rate-limited commit or gamma spend).
    /// Returns those tags for the pool.
    fn check_fee_free_wrapped_calls(
        who: &T::AccountId,
        call: &CallOf<T>,
    ) -> Result<Vec<Vec<u8>>, CustomTransactionError>
    where
        T: pallet_commitments::Config
            + pallet_proxy::Config
            + pallet_shield::Config
            + pallet_utility::Config,
        CallOf<T>: Dispatchable<RuntimeOrigin = OriginOf<T>>
            + IsSubType<Call<T>>
            + IsSubType<pallet_commitments::Call<T>>
            + IsSubType<pallet_proxy::Call<T>>
            + IsSubType<pallet_utility::Call<T>>
            + IsSubType<pallet_shield::Call<T>>,
        CommitmentPolicy<T>: CanCommit<T::AccountId, Error = Error<T>>,
    {
        use frame_support::traits::{Contains, InstanceFilter};

        // Signed dispatch applies the runtime's base filter (safe mode, no nested batches) to
        // the call and to every call it dispatches.
        ensure!(
            <T as frame_system::Config>::BaseCallFilter::contains(call),
            CustomTransactionError::BadRequest
        );
        let mut pending = Vec::new();
        if !Self::push_dispatched_calls(who, call, &[], false, &mut pending)? {
            return Ok(Vec::new());
        }

        let mut tags: Vec<Vec<u8>> = Vec::new();
        while let Some((signer, call, filters, in_batch_all)) = pending.pop() {
            let proxied: &<T as pallet_proxy::Config>::RuntimeCall = IsType::from_ref(call);
            ensure!(
                <T as frame_system::Config>::BaseCallFilter::contains(call),
                CustomTransactionError::BadRequest
            );
            ensure!(
                filters.iter().all(|proxy_type| proxy_type.filter(proxied)),
                CustomTransactionError::InvalidRealAccount
            );
            CheckColdkeySwap::<T>::check(&signer, call).map_err(CustomTransactionError::from)?;
            if Self::push_dispatched_calls(&signer, call, &filters, in_batch_all, &mut pending)? {
                continue;
            }

            Self::check_call_guards(&signer, call).map_err(CustomTransactionError::from)?;
            for tag in Self::provides_tags(&signer, call) {
                ensure!(
                    !tags.contains(&tag),
                    CustomTransactionError::RateLimitExceeded
                );
                tags.push(tag);
            }
        }
        Ok(tags)
    }

    /// Queue the calls `call` dispatches, with the account and proxy filters each dispatches
    /// under, if `call` is a `Proxy::proxy` or `Utility` wrapper. Returns whether it was one.
    #[allow(clippy::type_complexity)]
    fn push_dispatched_calls<'a>(
        signer: &T::AccountId,
        call: &'a CallOf<T>,
        filters: &[<T as pallet_proxy::Config>::ProxyType],
        in_batch_all: bool,
        pending: &mut Vec<(
            T::AccountId,
            &'a CallOf<T>,
            Vec<<T as pallet_proxy::Config>::ProxyType>,
            bool,
        )>,
    ) -> Result<bool, CustomTransactionError>
    where
        T: pallet_proxy::Config + pallet_utility::Config,
        CallOf<T>: IsSubType<pallet_proxy::Call<T>> + IsSubType<pallet_utility::Call<T>>,
    {
        let utility_call: Option<&pallet_utility::Call<T>> = call.is_sub_type();
        match utility_call {
            Some(
                pallet_utility::Call::batch { calls }
                | pallet_utility::Call::batch_all { calls }
                | pallet_utility::Call::force_batch { calls },
            ) => {
                let is_batch_all =
                    matches!(utility_call, Some(pallet_utility::Call::batch_all { .. }));
                ensure!(
                    !(in_batch_all && is_batch_all),
                    CustomTransactionError::BadRequest
                );
                let inner_in_batch_all = in_batch_all || is_batch_all;
                pending.extend(calls.iter().map(|inner| {
                    (
                        signer.clone(),
                        inner.into_ref(),
                        filters.to_vec(),
                        inner_in_batch_all,
                    )
                }));
                return Ok(true);
            }
            Some(pallet_utility::Call::as_derivative { index, call }) => {
                let derivative =
                    pallet_utility::Pallet::<T>::derivative_account_id(signer.clone(), *index)
                        .map_err(|_| CustomTransactionError::BadRequest)?;
                pending.push((
                    derivative,
                    call.as_ref().into_ref(),
                    filters.to_vec(),
                    in_batch_all,
                ));
                return Ok(true);
            }
            Some(pallet_utility::Call::if_else { main, fallback }) => {
                pending.push((
                    signer.clone(),
                    main.as_ref().into_ref(),
                    filters.to_vec(),
                    in_batch_all,
                ));
                pending.push((
                    signer.clone(),
                    fallback.as_ref().into_ref(),
                    filters.to_vec(),
                    in_batch_all,
                ));
                return Ok(true);
            }
            _ => {}
        }

        let proxy_call: Option<&pallet_proxy::Call<T>> = call.is_sub_type();
        if let Some(pallet_proxy::Call::proxy {
            real,
            force_proxy_type,
            call: inner,
        }) = proxy_call
        {
            let real = LookupOf::<T>::lookup(real.clone())
                .map_err(|_| CustomTransactionError::InvalidRealAccount)?;
            let def =
                pallet_proxy::Pallet::<T>::find_proxy(&real, signer, force_proxy_type.clone())
                    .map_err(|_| CustomTransactionError::InvalidRealAccount)?;
            ensure!(
                def.delay.is_zero(),
                CustomTransactionError::InvalidRealAccount
            );
            let mut inner_filters = filters.to_vec();
            inner_filters.push(def.proxy_type);
            pending.push((real, inner.as_ref().into_ref(), inner_filters, in_batch_all));
            return Ok(true);
        }
        Ok(false)
    }

    /// Validate basket trades nested in wrappers that can dispatch calls from a signed origin.
    ///
    /// Transaction extensions run only for the outer extrinsic. Walking these calls here keeps a
    /// dust trade from reaching dispatch (and charging the outer fee) through Utility or Proxy.
    fn check_basket_calls(who: &T::AccountId, call: &CallOf<T>) -> Result<(), Error<T>>
    where
        T: pallet_proxy::Config + pallet_utility::Config,
        CallOf<T>: IsSubType<Call<T>>
            + IsSubType<pallet_proxy::Call<T>>
            + IsSubType<pallet_utility::Call<T>>,
    {
        let mut pending = Vec::from([(who.clone(), call)]);

        while let Some((effective_signer, call)) = pending.pop() {
            let subtensor_call: Option<&Call<T>> = call.is_sub_type();
            match subtensor_call {
                Some(Call::swap_basket {
                    hotkey,
                    origin_netuid,
                    destination_netuid,
                    amount,
                    ..
                }) => {
                    Pallet::<T>::check_swap_basket(
                        &effective_signer,
                        hotkey,
                        *origin_netuid,
                        *destination_netuid,
                        amount.to_u64(),
                    )?;
                    Pallet::<T>::ensure_basket_trade_economic(*origin_netuid, amount.to_u64())?;
                    continue;
                }
                Some(Call::swap_basket_many { hotkey, legs }) => {
                    ensure!(!legs.is_empty(), Error::<T>::BasketSwapBatchEmpty);
                    for (origin_netuid, destination_netuid, amount, _) in legs {
                        Pallet::<T>::check_swap_basket(
                            &effective_signer,
                            hotkey,
                            *origin_netuid,
                            *destination_netuid,
                            amount.to_u64(),
                        )?;
                        Pallet::<T>::ensure_basket_trade_economic(*origin_netuid, amount.to_u64())?;
                    }
                    continue;
                }
                _ => {}
            }

            let utility_call: Option<&pallet_utility::Call<T>> = call.is_sub_type();
            match utility_call {
                Some(
                    pallet_utility::Call::batch { calls }
                    | pallet_utility::Call::batch_all { calls }
                    | pallet_utility::Call::force_batch { calls },
                ) => {
                    pending.extend(calls.iter().map(|inner| {
                        let inner: &CallOf<T> = inner.into_ref();
                        (effective_signer.clone(), inner)
                    }));
                    continue;
                }
                Some(pallet_utility::Call::as_derivative { index, call })
                | Some(pallet_utility::Call::as_protected_derivative { index, call }) => {
                    let derivative = pallet_utility::Pallet::<T>::derivative_account_id(
                        effective_signer,
                        *index,
                    )
                    .map_err(|_| Error::<T>::NonAssociatedColdKey)?;
                    let inner: &CallOf<T> = call.as_ref().into_ref();
                    pending.push((derivative, inner));
                    continue;
                }
                Some(pallet_utility::Call::as_safe_derivative { index, call }) => {
                    let derivative = pallet_utility::Pallet::<T>::safe_derivative_account_id(
                        effective_signer,
                        *index,
                    )
                    .map_err(|_| Error::<T>::NonAssociatedColdKey)?;
                    let inner: &CallOf<T> = call.as_ref().into_ref();
                    pending.push((derivative, inner));
                    continue;
                }
                Some(pallet_utility::Call::if_else { main, fallback }) => {
                    let main: &CallOf<T> = main.as_ref().into_ref();
                    let fallback: &CallOf<T> = fallback.as_ref().into_ref();
                    pending.push((effective_signer.clone(), main));
                    pending.push((effective_signer, fallback));
                    continue;
                }
                _ => {}
            }

            let proxy_call: Option<&pallet_proxy::Call<T>> = call.is_sub_type();
            match proxy_call {
                Some(pallet_proxy::Call::proxy {
                    real, call: inner, ..
                })
                | Some(pallet_proxy::Call::proxy_announced {
                    real, call: inner, ..
                }) => {
                    let real = LookupOf::<T>::lookup(real.clone())
                        .map_err(|_| Error::<T>::NonAssociatedColdKey)?;
                    let inner: &CallOf<T> = inner.as_ref().into_ref();
                    pending.push((real, inner));
                }
                _ => {}
            }
        }

        Ok(())
    }

    fn commitment_weight(call: &CallOf<T>) -> Weight
    where
        T: pallet_commitments::Config,
        CallOf<T>: IsSubType<pallet_commitments::Call<T>>,
    {
        let commitment_call: Option<&pallet_commitments::Call<T>> = call.is_sub_type();
        if matches!(
            commitment_call,
            Some(pallet_commitments::Call::set_commitment { .. })
        ) {
            CommitmentPolicy::<T>::validation_weight()
                .saturating_add(pallet_commitments::Pallet::<T>::validate_set_commitment_weight())
        } else {
            Weight::zero()
        }
    }

    fn basket_trade_weight(call: &CallOf<T>) -> Weight
    where
        T: pallet_proxy::Config + pallet_utility::Config,
        CallOf<T>: IsSubType<Call<T>>
            + IsSubType<pallet_proxy::Call<T>>
            + IsSubType<pallet_utility::Call<T>>,
    {
        let mut weight = Weight::zero();
        let mut pending = Vec::from([call]);

        while let Some(call) = pending.pop() {
            let subtensor_call: Option<&Call<T>> = call.is_sub_type();
            match subtensor_call {
                Some(Call::swap_basket { .. }) => {
                    weight = weight.saturating_add(Pallet::<T>::swap_basket_validation_weight());
                    continue;
                }
                Some(Call::swap_basket_many { legs, .. }) => {
                    weight = weight.saturating_add(
                        Pallet::<T>::swap_basket_validation_weight()
                            .saturating_mul(legs.len() as u64),
                    );
                    continue;
                }
                _ => {}
            }

            let utility_call: Option<&pallet_utility::Call<T>> = call.is_sub_type();
            match utility_call {
                Some(
                    pallet_utility::Call::batch { calls }
                    | pallet_utility::Call::batch_all { calls }
                    | pallet_utility::Call::force_batch { calls },
                ) => {
                    pending.extend(calls.iter().map(|inner| inner.into_ref()));
                    continue;
                }
                Some(pallet_utility::Call::as_derivative { call, .. })
                | Some(pallet_utility::Call::as_protected_derivative { call, .. }) => {
                    pending.push(call.as_ref().into_ref());
                    continue;
                }
                Some(pallet_utility::Call::as_safe_derivative { call, .. }) => {
                    // Validation resolves this effective signer independently of
                    // the later dispatch; charge that bounded derivation too.
                    weight = weight
                        .saturating_add(<T as pallet_utility::Config>::SafeDerivationWeight::get());
                    pending.push(call.as_ref().into_ref());
                    continue;
                }
                Some(pallet_utility::Call::if_else { main, fallback }) => {
                    pending.push(main.as_ref().into_ref());
                    pending.push(fallback.as_ref().into_ref());
                    continue;
                }
                _ => {}
            }

            let proxy_call: Option<&pallet_proxy::Call<T>> = call.is_sub_type();
            match proxy_call {
                Some(pallet_proxy::Call::proxy { call, .. })
                | Some(pallet_proxy::Call::proxy_announced { call, .. }) => {
                    pending.push(call.as_ref().into_ref());
                }
                _ => {}
            }
        }

        weight
    }

    fn pow_registration_tag(call: &CallOf<T>) -> Option<Vec<u8>>
    where
        CallOf<T>: IsSubType<Call<T>>,
    {
        match call.is_sub_type() {
            Some(Call::<T>::pow_register {
                work_block, hotkey, ..
            }) => Some((b"pow-registration", hotkey, work_block).encode()),
            _ => None,
        }
    }

    /// Pool tags for `call` dispatched as `who`, preventing duplicate fee-free operations
    /// from competing in the pool or packing into utility batches.
    fn provides_tags(who: &T::AccountId, call: &CallOf<T>) -> Vec<Vec<u8>>
    where
        T: pallet_commitments::Config,
        CallOf<T>: IsSubType<Call<T>> + IsSubType<pallet_commitments::Call<T>>,
    {
        let mut tags: Vec<Vec<u8>> = Self::pow_registration_tag(call).into_iter().collect();
        if let Some(subtensor_call) = call.is_sub_type() {
            tags.extend(CheckRateLimits::<T>::provides_tags(who, subtensor_call));
            match subtensor_call {
                Call::<T>::spend_gamma { netuid, .. } => {
                    tags.push((b"gamma-spend", who, netuid).encode());
                }
                Call::<T>::serve_axon { netuid, .. } | Call::<T>::serve_axon_tls { netuid, .. } => {
                    tags.push((b"serve-axon", who, netuid).encode());
                }
                Call::<T>::serve_prometheus { netuid, .. } => {
                    tags.push((b"serve-prometheus", who, netuid).encode());
                }
                Call::<T>::associate_evm_key { netuid, .. } => {
                    tags.push((b"associate-evm-key", who, netuid).encode());
                }
                _ => {}
            }
        }
        if let Some(pallet_commitments::Call::set_commitment { netuid, .. }) = call.is_sub_type() {
            tags.push((b"commitment", who, netuid).encode());
        }
        tags
    }

    /// Weight of [`Self::check_call_guards`] plus the coldkey-swap gate for one call.
    fn call_guards_weight(call: &CallOf<T>) -> Weight
    where
        T: pallet_commitments::Config + pallet_proxy::Config + pallet_shield::Config,
        CallOf<T>: Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo>
            + IsSubType<Call<T>>
            + IsSubType<pallet_commitments::Call<T>>
            + IsSubType<pallet_proxy::Call<T>>
            + IsSubType<pallet_shield::Call<T>>,
        OriginOf<T>: OriginTrait<AccountId = T::AccountId>,
    {
        use DispatchExtension as DE;
        let pow_weight = if matches!(call.is_sub_type(), Some(Call::<T>::pow_register { .. })) {
            <T as Config>::WeightInfo::check_pow_registration()
        } else {
            Weight::zero()
        };
        // The subnet, the service and the deposit.
        let spend_weight = if matches!(call.is_sub_type(), Some(Call::<T>::spend_gamma { .. })) {
            T::DbWeight::get().reads(3)
        } else {
            Weight::zero()
        };
        <CheckColdkeySwap<T> as DE<CallOf<T>>>::weight(call)
            .saturating_add(<CheckWeights<T> as DE<CallOf<T>>>::weight(call))
            .saturating_add(<CheckRateLimits<T> as DE<CallOf<T>>>::weight(call))
            .saturating_add(<CheckDelegateTake<T> as DE<CallOf<T>>>::weight(call))
            .saturating_add(<CheckServingEndpoints<T> as DE<CallOf<T>>>::weight(call))
            .saturating_add(<CheckEvmKeyAssociation<T> as DE<CallOf<T>>>::weight(call))
            .saturating_add(Self::commitment_weight(call))
            .saturating_add(pow_weight)
            .saturating_add(spend_weight)
    }

    /// Weight of [`Self::check_fee_free_wrapped_calls`]: the per-call checks of every dispatched
    /// call, plus one proxy lookup per `Proxy::proxy` hop. Zero unless the extrinsic is fee-free.
    fn fee_free_wrapped_weight(call: &CallOf<T>) -> Weight
    where
        T: pallet_commitments::Config
            + pallet_proxy::Config
            + pallet_shield::Config
            + pallet_utility::Config,
        CallOf<T>: Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo>
            + GetDispatchInfo
            + IsSubType<Call<T>>
            + IsSubType<pallet_commitments::Call<T>>
            + IsSubType<pallet_proxy::Call<T>>
            + IsSubType<pallet_utility::Call<T>>
            + IsSubType<pallet_shield::Call<T>>,
        OriginOf<T>: OriginTrait<AccountId = T::AccountId>,
    {
        use frame_support::dispatch::DispatchExtension as DE;
        use pallet_proxy::ProxyAccountPolicy as _;

        if call.get_dispatch_info().pays_fee != Pays::No {
            return Weight::zero();
        }

        let mut weight = Weight::zero();
        let mut pending = Vec::from([(call, true)]);
        while let Some((call, is_outer)) = pending.pop() {
            let inner_swap_weight = if is_outer {
                Weight::zero()
            } else {
                <CheckColdkeySwap<T> as DE<CallOf<T>>>::weight(call)
            };
            let utility_call: Option<&pallet_utility::Call<T>> = call.is_sub_type();
            match utility_call {
                Some(
                    pallet_utility::Call::batch { calls }
                    | pallet_utility::Call::batch_all { calls }
                    | pallet_utility::Call::force_batch { calls },
                ) => {
                    weight = weight.saturating_add(inner_swap_weight);
                    pending.extend(calls.iter().map(|inner| (inner.into_ref(), false)));
                    continue;
                }
                Some(pallet_utility::Call::as_derivative { call: inner, .. }) => {
                    weight = weight.saturating_add(inner_swap_weight);
                    pending.push((inner.as_ref().into_ref(), false));
                    continue;
                }
                Some(pallet_utility::Call::if_else { main, fallback }) => {
                    weight = weight.saturating_add(inner_swap_weight);
                    pending.push((main.as_ref().into_ref(), false));
                    pending.push((fallback.as_ref().into_ref(), false));
                    continue;
                }
                _ => {}
            }

            let proxy_call: Option<&pallet_proxy::Call<T>> = call.is_sub_type();
            if let Some(pallet_proxy::Call::proxy { call: inner, .. }) = proxy_call {
                weight = weight
                    .saturating_add(inner_swap_weight)
                    .saturating_add(T::DbWeight::get().reads(1))
                    .saturating_add(<T as pallet_proxy::Config>::AccountPolicy::weight());
                pending.push((inner.as_ref().into_ref(), false));
                continue;
            }

            // The outer call's own checks are already counted by `weight`.
            if !is_outer {
                weight = weight.saturating_add(Self::call_guards_weight(call));
            }
        }
        weight
    }
}

impl<T> TransactionExtension<CallOf<T>> for SubtensorTransactionExtension<T>
where
    T: Config
        + pallet_commitments::Config
        + pallet_proxy::Config
        + pallet_shield::Config
        + pallet_utility::Config
        + Send
        + Sync
        + TypeInfo,
    CallOf<T>: Dispatchable<RuntimeOrigin = OriginOf<T>, Info = DispatchInfo, PostInfo = PostDispatchInfo>
        + IsSubType<Call<T>>
        + IsSubType<pallet_commitments::Call<T>>
        + IsSubType<pallet_proxy::Call<T>>
        + IsSubType<pallet_utility::Call<T>>
        + IsSubType<pallet_shield::Call<T>>,
    OriginOf<T>: Clone + OriginTrait<AccountId = T::AccountId>,
    CommitmentPolicy<T>: CanCommit<T::AccountId, Error = Error<T>>,
{
    const IDENTIFIER: &'static str = "SubtensorTransactionExtension";

    type Implicit = ();
    type Val = ();
    type Pre = ();

    fn weight(&self, call: &CallOf<T>) -> Weight {
        Self::call_guards_weight(call)
            .saturating_add(Self::basket_trade_weight(call))
            .saturating_add(Self::fee_free_wrapped_weight(call))
    }

    fn validate(
        &self,
        origin: OriginOf<T>,
        call: &CallOf<T>,
        info: &DispatchInfoOf<CallOf<T>>,
        _len: usize,
        _self_implicit: Self::Implicit,
        _inherited_implication: &impl Implication,
        _source: TransactionSource,
    ) -> ValidateResult<Self::Val, CallOf<T>> {
        Self::check(&origin, call)
            .map_err(CustomTransactionError::from)
            .and_then(|()| {
                let mut validity = ValidTransaction::default();
                if let Some(Call::<T>::pow_register { work_block, .. }) = call.is_sub_type() {
                    validity.longevity = crate::subnets::registration::POW_MAX_WORK_AGE_BLOCKS
                        .saturating_sub(
                            Pallet::<T>::get_current_block_as_u64().saturating_sub(*work_block),
                        )
                        .saturating_add(1);
                }
                match origin.as_signer() {
                    Some(who) => {
                        validity.provides.extend(Self::provides_tags(who, call));
                        if info.pays_fee == Pays::No {
                            validity
                                .provides
                                .extend(Self::check_fee_free_wrapped_calls(who, call)?);
                        }
                    }
                    None => validity.provides.extend(Self::pow_registration_tag(call)),
                }
                Ok((validity, (), origin))
            })
            .map_err(TransactionValidityError::from)
    }

    impl_tx_ext_default!(CallOf<T>; prepare);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::SubtensorTransactionExtension;
    use crate::weights::WeightInfo as _;
    use crate::{
        CheckColdkeySwap, CheckDelegateTake, CheckEvmKeyAssociation, CheckRateLimits,
        CheckServingEndpoints, CheckWeights, ColdkeySwapAnnouncements, ColdkeySwapDisputes,
        tests::mock::*,
    };
    use frame_support::{
        assert_ok,
        dispatch::{DispatchExtension, GetDispatchInfo, Pays},
    };
    use frame_system::RawOrigin;
    use sp_core::U256;
    use sp_runtime::{
        traits::{DispatchInfoOf, Hash, TransactionExtension, TxBaseImplication},
        transaction_validity::{TransactionSource, TransactionValidityError, ValidTransaction},
    };
    use subtensor_runtime_common::{CustomTransactionError, MechId, NetUid};

    fn dispatch_info()
    -> sp_runtime::traits::DispatchInfoOf<<Test as frame_system::Config>::RuntimeCall> {
        DispatchInfoOf::<<Test as frame_system::Config>::RuntimeCall>::default()
    }

    fn validate_signed(
        signer: U256,
        call: &RuntimeCall,
    ) -> Result<ValidTransaction, TransactionValidityError> {
        SubtensorTransactionExtension::<Test>::new()
            .validate(
                RawOrigin::Signed(signer).into(),
                call,
                &dispatch_info(),
                0,
                (),
                &TxBaseImplication(()),
                TransactionSource::External,
            )
            .map(|(validity, _, _)| validity)
    }

    fn expected_transaction_extension_weight(call: &RuntimeCall) -> frame_support::weights::Weight {
        use DispatchExtension as DE;
        <CheckColdkeySwap<Test> as DE<RuntimeCall>>::weight(call)
            .saturating_add(<CheckWeights<Test> as DE<RuntimeCall>>::weight(call))
            .saturating_add(<CheckRateLimits<Test> as DE<RuntimeCall>>::weight(call))
            .saturating_add(<CheckDelegateTake<Test> as DE<RuntimeCall>>::weight(call))
            .saturating_add(<CheckServingEndpoints<Test> as DE<RuntimeCall>>::weight(
                call,
            ))
            .saturating_add(<CheckEvmKeyAssociation<Test> as DE<RuntimeCall>>::weight(
                call,
            ))
            .saturating_add(SubtensorTransactionExtension::<Test>::commitment_weight(
                call,
            ))
    }

    #[test]
    fn basket_validation_uses_safe_and_protected_derivative_signers() {
        new_test_ext(1).execute_with(|| {
            crate::BasketTradingEnabled::<Test>::put(true);
            let parent = U256::from(1);
            let hotkey = U256::from(2);
            let basket = RuntimeCall::SubtensorModule(crate::Call::swap_basket {
                hotkey,
                origin_netuid: NetUid::from(0),
                destination_netuid: NetUid::from(1),
                amount: 1_000_000_000u64.into(),
                min_amount_out: 0,
            });
            for safe in [false, true] {
                let child = if safe {
                    pallet_subtensor_utility::Pallet::<Test>::safe_derivative_account_id(parent, 7)
                } else {
                    pallet_subtensor_utility::Pallet::<Test>::derivative_account_id(parent, 7)
                }
                .unwrap();
                crate::Owner::<Test>::insert(hotkey, child);
                let wrapped = RuntimeCall::Utility(if safe {
                    pallet_subtensor_utility::Call::as_safe_derivative {
                        index: 7,
                        call: Box::new(basket.clone()),
                    }
                } else {
                    pallet_subtensor_utility::Call::as_protected_derivative {
                        index: 7,
                        call: Box::new(basket.clone()),
                    }
                });
                // Correct effective ownership reaches the following root-UID
                // check. Using the outer parent would fail ownership instead.
                assert_eq!(
                    validate_signed(parent, &wrapped).unwrap_err(),
                    CustomTransactionError::UidNotFound.into(),
                );
                crate::Owner::<Test>::insert(hotkey, parent);
                assert_eq!(
                    validate_signed(parent, &wrapped).unwrap_err(),
                    CustomTransactionError::NonAssociatedColdKey.into(),
                );
            }
        });
    }

    #[test]
    fn validate_accepts_calls_allowed_by_dispatch_extensions() {
        new_test_ext(1).execute_with(|| {
            let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });

            assert_ok!(validate_signed(U256::from(1), &call));
        });
    }

    #[test]
    #[allow(deprecated)]
    fn validate_maps_dispatch_extension_errors_to_transaction_errors() {
        new_test_ext(1).execute_with(|| {
            let coldkey = U256::from(1);
            let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
            let new_coldkey_hash =
                <Test as frame_system::Config>::Hashing::hash_of(&U256::from(99));
            let shield = RuntimeCall::Shield(pallet_shield::Call::submit_encrypted {
                ciphertext: vec![1, 2, 3, 4].try_into().unwrap(),
            });

            ColdkeySwapAnnouncements::<Test>::insert(
                coldkey,
                (System::block_number(), new_coldkey_hash),
            );
            let err = validate_signed(coldkey, &call).unwrap_err();
            assert_eq!(err, CustomTransactionError::ColdkeyInSwapSchedule.into());

            ColdkeySwapDisputes::<Test>::insert(coldkey, System::block_number());
            let err = validate_signed(coldkey, &call).unwrap_err();
            assert_eq!(err, CustomTransactionError::ColdkeySwapDisputed.into());
            assert_eq!(
                validate_signed(coldkey, &shield).unwrap_err(),
                CustomTransactionError::ColdkeySwapDisputed.into()
            );

            assert_ok!(SubtensorModule::reset_coldkey_swap_keep_locked(
                RuntimeOrigin::root(),
                coldkey
            ));
            let err = validate_signed(coldkey, &call).unwrap_err();
            assert_eq!(err, CustomTransactionError::ColdkeyInSwapSchedule.into());
            assert_ok!(validate_signed(coldkey, &shield));
            let clear =
                RuntimeCall::SubtensorModule(crate::Call::clear_coldkey_swap_announcement {});
            assert_eq!(
                validate_signed(coldkey, &clear).unwrap_err(),
                CustomTransactionError::ColdkeyInSwapSchedule.into()
            );
            let announce = RuntimeCall::SubtensorModule(crate::Call::announce_coldkey_swap {
                new_coldkey_hash,
            });
            assert_ok!(validate_signed(coldkey, &announce));
        });
    }

    #[test]
    fn pays_no_set_weights_validate_rejects_rate_limited_call() {
        new_test_ext(0).execute_with(|| {
            let netuid = NetUid::from(1);
            let hotkey = U256::from(1);
            let coldkey = U256::from(2);

            add_network_disable_commit_reveal(netuid, 1, 0);
            setup_reserves(
                netuid,
                1_000_000_000_000_u64.into(),
                1_000_000_000_000_u64.into(),
            );
            register_ok_neuron(netuid, hotkey, coldkey, 0);
            SubtensorModule::set_stake_threshold(0);

            SubtensorModule::set_weights_set_rate_limit(netuid, 100);
            System::set_block_number(10_u64);
            let uid = SubtensorModule::get_uid_for_net_and_hotkey(netuid, &hotkey).unwrap();
            let netuid_index = SubtensorModule::get_mechanism_storage_index(netuid, MechId::MAIN);
            SubtensorModule::set_last_update_for_uid(
                netuid_index,
                uid,
                SubtensorModule::get_current_block_as_u64(),
            );

            let call = RuntimeCall::SubtensorModule(SubtensorCall::set_weights {
                netuid,
                dests: vec![uid],
                weights: vec![1],
                version_key: 0,
            });

            assert_eq!(call.get_dispatch_info().pays_fee, Pays::No);
            let err = validate_signed(hotkey, &call).unwrap_err();
            assert_eq!(err, CustomTransactionError::RateLimitExceeded.into());
        });
    }

    // Free (`Pays::No`) weight calls that can only fail at dispatch must be refused at
    // validation, otherwise any key can fill blocks with them at no cost.
    #[test]
    #[allow(deprecated)]
    fn pays_no_weight_calls_that_would_fail_are_rejected_at_validate() {
        new_test_ext(0).execute_with(|| {
            let netuid = NetUid::from(1);
            let stranger = U256::from(777_777);
            add_network_disable_commit_reveal(netuid, 1, 0);
            setup_reserves(
                netuid,
                1_000_000_000_000_u64.into(),
                1_000_000_000_000_u64.into(),
            );
            SubtensorModule::set_stake_threshold(0);
            assert_eq!(Balances::free_balance(stranger), 0.into());

            // Empty per-subnet batches do nothing but are admitted for free without a bound.
            for call in [
                RuntimeCall::SubtensorModule(SubtensorCall::batch_set_weights {
                    netuids: vec![],
                    weights: vec![],
                    version_keys: vec![],
                }),
                RuntimeCall::SubtensorModule(SubtensorCall::batch_commit_weights {
                    netuids: vec![],
                    commit_hashes: vec![],
                }),
                RuntimeCall::SubtensorModule(SubtensorCall::batch_reveal_weights {
                    netuid,
                    uids_list: vec![],
                    values_list: vec![],
                    salts_list: vec![],
                    version_keys: vec![],
                }),
            ] {
                assert_eq!(call.get_dispatch_info().pays_fee, Pays::No);
                assert_eq!(
                    validate_signed(stranger, &call).unwrap_err(),
                    CustomTransactionError::BadRequest.into()
                );
            }
            let oversized_batch = RuntimeCall::SubtensorModule(SubtensorCall::batch_set_weights {
                netuids: vec![codec::Compact(netuid); 1_000],
                weights: vec![vec![]; 1_000],
                version_keys: vec![codec::Compact(0_u64); 1_000],
            });
            assert_eq!(
                validate_signed(stranger, &oversized_batch).unwrap_err(),
                CustomTransactionError::BadRequest.into()
            );

            // set_weights from a hotkey without a uid is a guaranteed dispatch failure.
            let set_weights = RuntimeCall::SubtensorModule(SubtensorCall::set_weights {
                netuid,
                dests: vec![0],
                weights: vec![1],
                version_key: 0,
            });
            assert_eq!(
                validate_signed(stranger, &set_weights).unwrap_err(),
                CustomTransactionError::UidNotFound.into()
            );

            // set_weights on a commit-reveal subnet always fails at dispatch.
            let hotkey = U256::from(1);
            let coldkey = U256::from(2);
            register_ok_neuron(netuid, hotkey, coldkey, 0);
            assert_ok!(validate_signed(hotkey, &set_weights));
            SubtensorModule::set_commit_reveal_weights_enabled(netuid, true);
            assert_eq!(
                validate_signed(hotkey, &set_weights).unwrap_err(),
                CustomTransactionError::BadRequest.into()
            );
        });
    }

    // A free `spend_gamma` that would fail at dispatch is refused at validation, and spends from
    // one deposit share a pool tag, so only spends that burn gamma enter a block.
    #[test]
    fn pays_no_spend_gamma_that_would_fail_is_rejected_at_validate() {
        new_test_ext(1).execute_with(|| {
            let netuid = NetUid::from(1);
            let (hotkey, service) = (U256::from(1), U256::from(2));
            let minimum = crate::MIN_GAMMA_AMOUNT;
            add_network(netuid, 1, 0);
            let spend = |amount: u64| {
                RuntimeCall::SubtensorModule(SubtensorCall::spend_gamma {
                    service,
                    netuid,
                    amount: amount.into(),
                })
            };
            assert_eq!(spend(minimum).get_dispatch_info().pays_fee, Pays::No);
            let bad_request = CustomTransactionError::BadRequest.into();

            // No service, then no deposit.
            crate::GammaDeposits::<Test>::insert(
                netuid,
                hotkey,
                crate::GammaDeposit {
                    coldkey: U256::from(3),
                    balance: (2 * minimum).into(),
                    daily_spend_cap: None,
                },
            );
            assert_eq!(validate_signed(hotkey, &spend(minimum)), Err(bad_request));
            let url = frame_support::BoundedVec::truncate_from(b"u".to_vec());
            crate::Services::<Test>::insert(netuid, service, crate::ServiceInfo { url });
            assert_eq!(
                validate_signed(U256::from(4), &spend(minimum)),
                Err(bad_request)
            );
            assert_eq!(
                validate_signed(hotkey, &spend(minimum - 1)),
                Err(CustomTransactionError::StakeAmountTooLow.into())
            );
            assert_eq!(
                validate_signed(hotkey, &spend(2 * minimum + 1)),
                Err(bad_request)
            );
            let first = validate_signed(hotkey, &spend(minimum)).unwrap();
            let second = validate_signed(hotkey, &spend(2 * minimum)).unwrap();
            assert_eq!(first.provides.len(), 1);
            assert_eq!(first.provides, second.provides);

            // A free batch is checked spend by spend and holds one spend per deposit.
            let batch = |calls: Vec<RuntimeCall>| {
                let call = RuntimeCall::Utility(pallet_subtensor_utility::Call::batch { calls });
                assert_eq!(call.get_dispatch_info().pays_fee, Pays::No);
                SubtensorTransactionExtension::<Test>::new()
                    .validate(
                        RawOrigin::Signed(hotkey).into(),
                        &call,
                        &call.get_dispatch_info(),
                        0,
                        (),
                        &TxBaseImplication(()),
                        TransactionSource::External,
                    )
                    .map(|(validity, _, _)| validity.provides)
            };
            assert_eq!(batch(vec![spend(minimum)]), Ok(first.provides));
            assert_eq!(batch(vec![spend(2 * minimum + 1)]), Err(bad_request));
            assert_eq!(
                batch(vec![spend(minimum), spend(minimum)]),
                Err(CustomTransactionError::RateLimitExceeded.into())
            );
        });
    }

    // A proxied spend is checked and tagged as a spend of the real hotkey, and only under a
    // proxy type that admits it.
    #[test]
    fn proxied_spend_gamma_is_checked_as_the_real_hotkeys_spend() {
        new_test_ext(1).execute_with(|| {
            use subtensor_runtime_common::{ProxyType, TaoBalance};
            let netuid = NetUid::from(1);
            let (hotkey, service, delegate) = (U256::from(1), U256::from(2), U256::from(4));
            let minimum = crate::MIN_GAMMA_AMOUNT;
            add_network(netuid, 1, 0);
            let url = frame_support::BoundedVec::truncate_from(b"u".to_vec());
            crate::Services::<Test>::insert(netuid, service, crate::ServiceInfo { url });
            let spend = RuntimeCall::SubtensorModule(SubtensorCall::spend_gamma {
                service,
                netuid,
                amount: minimum.into(),
            });
            let proxied = RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
                real: hotkey,
                force_proxy_type: None,
                call: Box::new(spend.clone()),
            });
            assert_eq!(proxied.get_dispatch_info().pays_fee, Pays::No);
            let validate = |signer: U256, call: &RuntimeCall| {
                SubtensorTransactionExtension::<Test>::new()
                    .validate(
                        RawOrigin::Signed(signer).into(),
                        call,
                        &call.get_dispatch_info(),
                        0,
                        (),
                        &TxBaseImplication(()),
                        TransactionSource::External,
                    )
                    .map(|(validity, _, _)| validity.provides)
            };
            add_balance_to_coldkey_account(&hotkey, TaoBalance::new(1_000_000_000));
            assert_ok!(Proxy::add_proxy(
                RuntimeOrigin::signed(hotkey),
                delegate,
                ProxyType::Any,
                0
            ));
            crate::GammaDeposits::<Test>::insert(
                netuid,
                delegate,
                crate::GammaDeposit {
                    coldkey: U256::from(3),
                    balance: minimum.into(),
                    daily_spend_cap: None,
                },
            );
            assert_eq!(
                validate(delegate, &proxied),
                Err(CustomTransactionError::BadRequest.into())
            );

            crate::GammaDeposits::<Test>::insert(
                netuid,
                hotkey,
                crate::GammaDeposit {
                    coldkey: U256::from(3),
                    balance: minimum.into(),
                    daily_spend_cap: None,
                },
            );
            assert_eq!(validate(delegate, &proxied), validate(hotkey, &spend));
            assert_ne!(validate(delegate, &proxied), validate(delegate, &spend));

            assert_ok!(Proxy::remove_proxies(RuntimeOrigin::signed(hotkey)));
            assert_ok!(Proxy::add_proxy(
                RuntimeOrigin::signed(hotkey),
                delegate,
                ProxyType::Lock,
                0
            ));
            assert_eq!(
                validate(delegate, &proxied),
                Err(CustomTransactionError::InvalidRealAccount.into())
            );
        });
    }

    // Batched weight calls declare one full per-item unit so the block scheduler books the
    // work they run instead of a constant.
    #[test]
    fn batched_weight_calls_declare_per_item_weight() {
        new_test_ext(0).execute_with(|| {
            let netuid = NetUid::from(1);
            let one_item = |items: usize| {
                RuntimeCall::SubtensorModule(SubtensorCall::batch_set_weights {
                    netuids: vec![codec::Compact(netuid); items],
                    weights: vec![vec![(codec::Compact(0_u16), codec::Compact(1_u16))]; items],
                    version_keys: vec![codec::Compact(0_u64); items],
                })
                .get_dispatch_info()
                .call_weight
            };
            let per_item = <Test as crate::Config>::WeightInfo::set_mechanism_weights(1);
            assert!(one_item(1).all_gte(per_item));
            assert!(one_item(8).all_gte(one_item(1).saturating_add(per_item.saturating_mul(7))));

            let commit_batch = |items: usize| {
                RuntimeCall::SubtensorModule(SubtensorCall::batch_commit_weights {
                    netuids: vec![codec::Compact(netuid); items],
                    commit_hashes: vec![sp_core::H256::zero(); items],
                })
                .get_dispatch_info()
                .call_weight
            };
            let per_commit = <Test as crate::Config>::WeightInfo::commit_weights();
            assert!(
                commit_batch(8)
                    .all_gte(commit_batch(1).saturating_add(per_commit.saturating_mul(7)))
            );

            let reveal = |uids: usize| {
                RuntimeCall::SubtensorModule(SubtensorCall::reveal_weights {
                    netuid,
                    uids: vec![0; uids],
                    values: vec![1; uids],
                    salt: vec![1],
                    version_key: 0,
                })
                .get_dispatch_info()
                .call_weight
            };
            assert!(
                reveal(4096)
                    .all_gte(<Test as crate::Config>::WeightInfo::reveal_mechanism_weights(4096))
            );
            assert!(reveal(4096).all_gt(reveal(1)));
        });
    }

    #[test]
    fn validate_rejects_ineligible_metadata_commitment() {
        new_test_ext(0).execute_with(|| {
            let netuid = NetUid::from(1);
            let hotkey = U256::from(1);
            let coldkey = U256::from(2);
            let commitment_call = || {
                RuntimeCall::Commitments(pallet_commitments::Call::set_commitment {
                    netuid,
                    info: Box::new(pallet_commitments::CommitmentInfo {
                        fields: frame_support::BoundedVec::default(),
                    }),
                })
            };

            assert_eq!(
                validate_signed(hotkey, &commitment_call()).unwrap_err(),
                CustomTransactionError::SubnetNotExists.into()
            );

            add_network(netuid, 1, 0);
            assert_eq!(
                validate_signed(hotkey, &commitment_call()).unwrap_err(),
                CustomTransactionError::UidNotFound.into()
            );

            setup_reserves(
                netuid,
                1_000_000_000_000_u64.into(),
                1_000_000_000_000_u64.into(),
            );
            register_ok_neuron(netuid, hotkey, coldkey, 0);
            assert_ok!(validate_signed(hotkey, &commitment_call()));
        });
    }

    #[test]
    fn timelocked_commits_reject_at_validity_and_conflict_in_pool() {
        new_test_ext(0).execute_with(|| {
            let netuid = NetUid::from(1);
            let hotkey = U256::from(1);
            let coldkey = U256::from(2);

            add_network(netuid, 1, 0);
            setup_reserves(
                netuid,
                1_000_000_000_000_u64.into(),
                1_000_000_000_000_u64.into(),
            );
            register_ok_neuron(netuid, hotkey, coldkey, 0);
            SubtensorModule::set_stake_threshold(0);
            SubtensorModule::set_weights_set_rate_limit(netuid, 100);
            System::set_block_number(10_u64);
            let uid = SubtensorModule::get_uid_for_net_and_hotkey(netuid, &hotkey).unwrap();
            let netuid_index = SubtensorModule::get_mechanism_storage_index(netuid, MechId::MAIN);
            SubtensorModule::set_last_update_for_uid(netuid_index, uid, 10);

            let call =
                RuntimeCall::SubtensorModule(SubtensorCall::commit_timelocked_mechanism_weights {
                    netuid,
                    mecid: MechId::MAIN,
                    commit: Default::default(),
                    reveal_round: 1,
                    commit_reveal_version: 4,
                });
            assert_eq!(
                validate_signed(hotkey, &call).unwrap_err(),
                CustomTransactionError::RateLimitExceeded.into()
            );

            System::set_block_number(200_u64);
            let first = validate_signed(hotkey, &call).unwrap();
            let second = validate_signed(hotkey, &call).unwrap();
            assert_eq!(first.provides.len(), 1);
            assert_eq!(first.provides, second.provides);
        });
    }

    #[test]
    fn timelocked_commits_with_zero_rate_limit_do_not_conflict_in_pool() {
        new_test_ext(0).execute_with(|| {
            let netuid = NetUid::from(1);
            let hotkey = U256::from(1);
            let coldkey = U256::from(2);

            add_network(netuid, 1, 0);
            setup_reserves(
                netuid,
                1_000_000_000_000_u64.into(),
                1_000_000_000_000_u64.into(),
            );
            register_ok_neuron(netuid, hotkey, coldkey, 0);
            SubtensorModule::set_stake_threshold(0);
            SubtensorModule::set_weights_set_rate_limit(netuid, 0);

            let call =
                RuntimeCall::SubtensorModule(SubtensorCall::commit_timelocked_mechanism_weights {
                    netuid,
                    mecid: MechId::MAIN,
                    commit: Default::default(),
                    reveal_round: 1,
                    commit_reveal_version: 4,
                });

            let first = validate_signed(hotkey, &call).unwrap();
            let second = validate_signed(hotkey, &call).unwrap();
            assert!(first.provides.is_empty());
            assert!(second.provides.is_empty());
        });
    }

    #[test]
    fn weight_matches_top_level_dispatch_extension_checks() {
        new_test_ext(1).execute_with(|| {
            let extension = SubtensorTransactionExtension::<Test>::new();
            let calls = [
                RuntimeCall::System(frame_system::Call::remark { remark: vec![] }),
                RuntimeCall::SubtensorModule(SubtensorCall::set_weights {
                    netuid: NetUid::from(1),
                    dests: vec![0],
                    weights: vec![1],
                    version_key: 0,
                }),
                RuntimeCall::SubtensorModule(SubtensorCall::register_network {
                    hotkey: U256::from(9),
                }),
                RuntimeCall::Commitments(pallet_commitments::Call::set_commitment {
                    netuid: NetUid::from(1),
                    info: Box::new(pallet_commitments::CommitmentInfo {
                        fields: frame_support::BoundedVec::default(),
                    }),
                }),
            ];

            for call in calls {
                assert_eq!(
                    TransactionExtension::weight(&extension, &call),
                    expected_transaction_extension_weight(&call)
                );
            }
        });
    }

    fn validate_free(
        signer: U256,
        call: &RuntimeCall,
    ) -> Result<Vec<Vec<u8>>, TransactionValidityError> {
        let di = call.get_dispatch_info();
        assert_eq!(di.pays_fee, Pays::No);
        SubtensorTransactionExtension::<Test>::new()
            .validate(
                RawOrigin::Signed(signer).into(),
                call,
                &di,
                0,
                (),
                &TxBaseImplication(()),
                TransactionSource::External,
            )
            .map(|(v, _, _)| v.provides)
    }

    #[test]
    fn pays_no_set_commitment_validation_rejects_failing_calls_and_tags_pool() {
        use codec::Encode;
        use pallet_commitments::{
            CommitBurnConfig, CommitBurnParameters, CommitmentInfo, Data, MaxSpace,
        };
        use subtensor_runtime_common::{NetUidStorageIndex, TaoBalance};

        new_test_ext(0).execute_with(|| {
            let (netuid, other_netuid, hotkey, coldkey) = (
                NetUid::from(1),
                NetUid::from(2),
                U256::from(1),
                U256::from(2),
            );
            for net in [netuid, other_netuid] {
                add_network(net, 100, 0);
                setup_reserves(
                    net,
                    1_000_000_000_000_u64.into(),
                    1_000_000_000_000_u64.into(),
                );
                register_ok_neuron(net, hotkey, coldkey, 0);
            }
            let info = |field: Data| {
                Box::new(CommitmentInfo {
                    fields: vec![field].try_into().unwrap(),
                })
            };
            let make_call = |netuid, field| {
                RuntimeCall::Commitments(pallet_commitments::Call::set_commitment {
                    netuid,
                    info: info(field),
                })
            };
            let batch =
                |calls| RuntimeCall::Utility(pallet_subtensor_utility::Call::batch { calls });

            let valid_call = make_call(netuid, Data::None);
            assert_eq!(valid_call.get_dispatch_info().pays_fee, Pays::No);

            let burn_key = (NetUidStorageIndex::from(netuid), 0u8);
            CommitBurnConfig::<Test>::insert(
                burn_key,
                CommitBurnParameters {
                    enabled: true,
                    burn: TaoBalance::from(1_000u64),
                    min_burn: TaoBalance::from(1_000u64),
                    max_burn: TaoBalance::from(10_000u64),
                    half_life: 0,
                    increase_mult: substrate_fixed::types::U64F64::from_num(1),
                    last_update_block: 0,
                },
            );
            assert_eq!(
                validate_signed(hotkey, &valid_call).unwrap_err(),
                CustomTransactionError::BadRequest.into()
            );
            CommitBurnConfig::<Test>::remove(burn_key);

            let bad_reveal = make_call(
                netuid,
                Data::TimelockRevealFailed {
                    encrypted: vec![1u8; 8].try_into().unwrap(),
                    reveal_round: 1,
                },
            );
            assert_eq!(
                validate_signed(hotkey, &bad_reveal).unwrap_err(),
                CustomTransactionError::BadRequest.into()
            );

            let first = validate_signed(hotkey, &valid_call).unwrap();
            let other = validate_signed(hotkey, &make_call(other_netuid, Data::None)).unwrap();
            assert_eq!(
                first.provides,
                vec![(b"commitment", hotkey, netuid).encode()]
            );
            assert_ne!(first.provides, other.provides);

            assert_eq!(
                validate_free(hotkey, &batch(vec![valid_call.clone()])),
                Ok(first.provides)
            );
            assert_eq!(
                validate_free(hotkey, &batch(vec![valid_call.clone(), valid_call.clone()])),
                Err(CustomTransactionError::RateLimitExceeded.into())
            );
            assert_eq!(
                validate_free(hotkey, &batch(vec![bad_reveal])),
                Err(CustomTransactionError::BadRequest.into())
            );

            MaxSpace::<Test>::set(100);
            assert_ok!(Commitments::set_commitment(
                RuntimeOrigin::signed(hotkey),
                netuid,
                info(Data::None)
            ));
            assert_eq!(
                validate_signed(hotkey, &valid_call).unwrap_err(),
                CustomTransactionError::RateLimitExceeded.into()
            );
            assert_eq!(
                validate_free(hotkey, &batch(vec![valid_call])),
                Err(CustomTransactionError::RateLimitExceeded.into())
            );
        });
    }

    #[test]
    fn fee_free_pool_tags_block_duplicate_force_batches() {
        use codec::Encode;
        use sp_core::{H160, Pair, ecdsa, keccak_256};

        new_test_ext(0).execute_with(|| {
            let (sn1, sn2, hk, ck) = (
                NetUid::from(1),
                NetUid::from(2),
                U256::from(1),
                U256::from(2),
            );
            for sn in [sn1, sn2] {
                add_network_disable_commit_reveal(sn, 1, 0);
                setup_reserves(
                    sn,
                    1_000_000_000_000_u64.into(),
                    1_000_000_000_000_u64.into(),
                );
                register_ok_neuron(sn, hk, ck, 0);
                SubtensorModule::set_weights_set_rate_limit(sn, 100);
            }
            SubtensorModule::set_stake_threshold(0);
            let bn = EvmKeyAssociateRateLimit::get().max(200);
            System::set_block_number(bn);
            let tags = |c: &RuntimeCall| validate_signed(hk, c).unwrap().provides;
            let check_dup = |a: RuntimeCall, b: RuntimeCall| {
                let fb = RuntimeCall::Utility(pallet_subtensor_utility::Call::force_batch {
                    calls: vec![a, b],
                });
                assert_eq!(
                    validate_free(hk, &fb).unwrap_err(),
                    CustomTransactionError::RateLimitExceeded.into()
                );
            };

            let ip = u128::from(u32::from_be_bytes([8, 8, 8, 8]));
            let axon = RuntimeCall::SubtensorModule(SubtensorCall::serve_axon {
                netuid: sn1,
                version: 1,
                ip,
                port: 1,
                ip_type: 4,
                protocol: 0,
                placeholder1: 0,
                placeholder2: 0,
            });
            let axon_tls = RuntimeCall::SubtensorModule(SubtensorCall::serve_axon_tls {
                netuid: sn1,
                version: 1,
                ip,
                port: 1,
                ip_type: 4,
                protocol: 0,
                placeholder1: 0,
                placeholder2: 0,
                certificate: vec![1; 65],
            });
            assert_eq!((tags(&axon).len(), tags(&axon)), (1, tags(&axon_tls)));
            check_dup(axon, axon_tls);

            let prom = RuntimeCall::SubtensorModule(SubtensorCall::serve_prometheus {
                netuid: sn1,
                version: 1,
                ip,
                port: 1,
                ip_type: 4,
            });
            let pair = ecdsa::Pair::generate().0;
            let secp = libsecp256k1::PublicKey::parse_compressed(&pair.public().0).unwrap();
            let evm_key = H160::from_slice(&keccak_256(&secp.serialize()[1..])[12..]);
            let mut sig = pair.sign_prehashed(&SubtensorModule::hash_message_eip191(
                [hk.encode().as_slice(), &keccak_256(&bn.encode())].concat(),
            ));
            sig.0[64] += 27;
            let evm = RuntimeCall::SubtensorModule(SubtensorCall::associate_evm_key {
                netuid: sn1,
                evm_key,
                block_number: bn,
                signature: sig,
            });
            for call in [prom, evm] {
                assert_eq!(tags(&call).len(), 1);
                check_dup(call.clone(), call);
            }

            let uid1 = SubtensorModule::get_uid_for_net_and_hotkey(sn1, &hk).unwrap();
            let uid2 = SubtensorModule::get_uid_for_net_and_hotkey(sn2, &hk).unwrap();
            let set_sn2 = RuntimeCall::SubtensorModule(SubtensorCall::set_weights {
                netuid: sn2,
                dests: vec![uid2],
                weights: vec![1],
                version_key: 0,
            });
            let batch_set = RuntimeCall::SubtensorModule(SubtensorCall::batch_set_weights {
                netuids: vec![codec::Compact(sn1), codec::Compact(sn2)],
                weights: vec![
                    vec![(codec::Compact(uid1), codec::Compact(1))],
                    vec![(codec::Compact(uid2), codec::Compact(1))],
                ],
                version_keys: vec![codec::Compact(0); 2],
            });
            assert_eq!(tags(&batch_set).len(), 2);
            assert!(tags(&batch_set).contains(tags(&set_sn2).first().unwrap()));
            check_dup(batch_set, set_sn2);

            for sn in [sn1, sn2] {
                SubtensorModule::set_commit_reveal_weights_enabled(sn, true);
            }
            let batch_commit = RuntimeCall::SubtensorModule(SubtensorCall::batch_commit_weights {
                netuids: vec![codec::Compact(sn1), codec::Compact(sn2)],
                commit_hashes: vec![sp_core::H256::repeat_byte(1), sp_core::H256::repeat_byte(2)],
            });
            assert_eq!(tags(&batch_commit).len(), 2);
            check_dup(batch_commit.clone(), batch_commit);

            let hash = SubtensorModule::get_commit_hash(&hk, sn2.into(), &[uid2], &[1], &[1], 0);
            assert_ok!(SubtensorModule::commit_weights(
                RuntimeOrigin::signed(hk),
                sn2,
                hash
            ));
            step_epochs(2, sn2);
            let reveal = RuntimeCall::SubtensorModule(SubtensorCall::reveal_weights {
                netuid: sn2,
                uids: vec![uid2],
                values: vec![1],
                salt: vec![1],
                version_key: 0,
            });
            assert_eq!(tags(&reveal).len(), 1);
            check_dup(reveal.clone(), reveal);

            let delegate = U256::from(88);
            let mid = U256::from(89);
            add_balance_to_coldkey_account(
                &hk,
                subtensor_runtime_common::TaoBalance::new(10_000_000_000),
            );
            add_balance_to_coldkey_account(
                &mid,
                subtensor_runtime_common::TaoBalance::new(10_000_000_000),
            );
            assert_ok!(Proxy::add_proxy(
                RuntimeOrigin::signed(hk),
                delegate,
                subtensor_runtime_common::ProxyType::Any,
                0
            ));
            let leaf = RuntimeCall::SubtensorModule(SubtensorCall::serve_axon {
                netuid: sn1,
                version: 1,
                ip,
                port: 1,
                ip_type: 4,
                protocol: 0,
                placeholder1: 0,
                placeholder2: 0,
            });
            let nested_batch_all =
                RuntimeCall::Utility(pallet_subtensor_utility::Call::batch_all {
                    calls: vec![RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
                        real: hk,
                        force_proxy_type: None,
                        call: Box::new(RuntimeCall::Utility(
                            pallet_subtensor_utility::Call::batch_all {
                                calls: vec![leaf.clone()],
                            },
                        )),
                    })],
                });
            assert_eq!(
                validate_free(delegate, &nested_batch_all).unwrap_err(),
                CustomTransactionError::BadRequest.into()
            );

            assert_ok!(Proxy::add_proxy(
                RuntimeOrigin::signed(hk),
                mid,
                subtensor_runtime_common::ProxyType::Any,
                0
            ));
            assert_ok!(Proxy::add_proxy(
                RuntimeOrigin::signed(mid),
                delegate,
                subtensor_runtime_common::ProxyType::Any,
                0
            ));
            ColdkeySwapAnnouncements::<Test>::insert(mid, (100u64, sp_core::H256::repeat_byte(9)));
            let swap_mid_proxy = RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
                real: mid,
                force_proxy_type: None,
                call: Box::new(RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
                    real: hk,
                    force_proxy_type: None,
                    call: Box::new(leaf),
                })),
            });
            assert_eq!(
                validate_free(delegate, &swap_mid_proxy).unwrap_err(),
                CustomTransactionError::from(crate::Error::<Test>::ColdkeySwapAnnounced).into()
            );
        });
    }
}
