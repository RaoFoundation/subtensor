use crate::{NORMAL_DISPATCH_BASE_PRIORITY, OPERATIONAL_DISPATCH_PRIORITY, Weight};
use codec::{Decode, DecodeWithMemTracking, Encode};
use frame_election_provider_support::private::sp_arithmetic::traits::SaturatedConversion;
use frame_support::dispatch::{DispatchClass, DispatchInfo, Pays, PostDispatchInfo};
use frame_support::pallet_prelude::TypeInfo;
use frame_support::traits::{Get, InstanceFilter, IsSubType, IsType};
use pallet_subtensor_proxy as pallet_proxy;
use pallet_subtensor_utility as pallet_utility;
use pallet_transaction_payment::OnChargeTransaction;
use pallet_transaction_payment::{ChargeTransactionPayment, Config, Pre, Val};
use sp_runtime::DispatchResult;
use sp_runtime::traits::{
    AsSystemOriginSigner, DispatchInfoOf, DispatchOriginOf, Dispatchable, Implication,
    PostDispatchInfoOf, StaticLookup, TransactionExtension, TransactionExtensionMetadata,
    ValidateResult, Zero,
};
use sp_runtime::transaction_validity::{
    InvalidTransaction, TransactionPriority, TransactionSource, TransactionValidity,
    TransactionValidityError,
};
use sp_std::vec::Vec;
use subtensor_macros::freeze_struct;

type BalanceOf<T> = <<T as Config>::OnChargeTransaction as OnChargeTransaction<T>>::Balance;

type RuntimeCallOf<T> = <T as frame_system::Config>::RuntimeCall;
type RuntimeOriginOf<T> = <T as frame_system::Config>::RuntimeOrigin;
type AccountIdOf<T> = <T as frame_system::Config>::AccountId;
type LookupOf<T> = <T as frame_system::Config>::Lookup;

const MAX_REAL_PAYS_FEE_PROXY_DEPTH: u8 = 3;
/// Bound on nested `Utility`/`Proxy` wrappers when fee sponsorship re-applies a
/// proxy type filter to children (batches, `as_derivative`, `if_else`, and
/// nested `Proxy::proxy` / `proxy_announced`; `with_weight` and `dispatch_as*`
/// are denied).
const MAX_FEE_SPONSORSHIP_BATCH_DEPTH: u32 = 4;

/// Runtime-supplied policy: which calls have their fee charged to the signing
/// hotkey's coldkey. Keeping the concrete list in the runtime (see `fee_filters`)
/// lets this generic extension stay free of a hardcoded allow-list.
pub trait ColdkeyFeeCallFilter<Call> {
    fn charges_coldkey(call: &Call) -> bool;

    /// Unwrap a top-level deposit-ceiling guard (`Utility::batch_all([check_registration_deposit,
    /// inner])`) so proxy `RealPaysFee` sponsorship stays intact on first-spend off-curve
    /// auto-registration for `Pays::Yes` calls (`Pays::No` calls stay billed to the signer).
    fn unwrap_deposit_guard(call: &Call) -> &Call {
        call
    }
}

/// Weight subsidies apply only to fees, never to block admission or execution accounting.
pub trait FeeWeightDiscount<Call> {
    /// Weight to subtract from `info.call_weight` before pricing the fee.
    fn fee_weight_discount(call: &Call, info: &DispatchInfo) -> Weight;
    /// Fixed compatibility credits also deducted after dispatch refunds. Unlike
    /// allowance caps, these compensate work added to both declared and actual weight.
    fn fee_refund_discount(call: &Call) -> Weight {
        let _ = call;
        Weight::zero()
    }
    fn fee_discount_overhead(call: &Call) -> Weight;
}

pub fn fee_dispatch_info(info: &DispatchInfo, discount: Weight) -> DispatchInfo {
    DispatchInfo {
        call_weight: info.call_weight.saturating_sub(discount),
        ..*info
    }
}

/// Calls whose execution fee is replaced by gas after dispatch.
pub trait GasPaidExecution<Call> {
    fn gas_paid_execution(call: &Call) -> bool;

    /// Whether the active extrinsic carries a native post-quantum authorization
    /// whose base, byte-length, and verification fees must be retained even when
    /// EVM gas covers inner call execution.
    fn retains_authorization_fee() -> bool {
        false
    }

    /// True when the classical-signature emergency freeze applies to the current
    /// transaction, banning self-paid tips that could burn a victim's balance.
    fn classical_freeze_active() -> bool {
        false
    }
}

#[freeze_struct("84732a1b48b3e34f")]
#[derive(Encode, Decode, DecodeWithMemTracking, Clone, Eq, PartialEq, TypeInfo)]
#[scale_info(skip_type_params(T))]
pub struct ChargeTransactionPaymentWrapper<T: Config, const AUTHORIZED: bool = false> {
    inner: ChargeTransactionPayment<T>,
}

impl<T: Config, const AUTHORIZED: bool> core::fmt::Debug
    for ChargeTransactionPaymentWrapper<T, AUTHORIZED>
{
    #[cfg(feature = "std")]
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(f, "ChargeTransactionPaymentWrapper",)
    }
    #[cfg(not(feature = "std"))]
    fn fmt(&self, _: &mut core::fmt::Formatter) -> core::fmt::Result {
        Ok(())
    }
}

impl<T: Config, const AUTHORIZED: bool> ChargeTransactionPaymentWrapper<T, AUTHORIZED>
where
    T::RuntimeCall: Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo>,
    BalanceOf<T>: Send + Sync,
{
    /// A local pipeline marker only; authorization is proven by the preceding
    /// extension. No extra bytes or registry reads are needed to retain its fee.
    pub fn with_account_authorization(self) -> ChargeTransactionPaymentWrapper<T, true> {
        ChargeTransactionPaymentWrapper { inner: self.inner }
    }

    pub fn new(fee: BalanceOf<T>) -> Self {
        let inner = ChargeTransactionPayment::<T>::from(fee);
        Self { inner }
    }

    pub fn tip(&self) -> BalanceOf<T> {
        self.inner.tip()
    }
}

/// Resolve the account, other than the signer, that a signed transaction's fee is
/// charged to, or `None` when the signer pays its own fee.
///
/// This is the single definition of "someone else pays": [`ChargeTransactionPaymentWrapper`]
/// charges the returned account, and `CheckNonce` admits a signer that has no account
/// reference of its own only when this returns an account other than the signer. A
/// proxy `RealPaysFee` opt-in takes precedence; otherwise an owned hotkey's coldkey pays
/// for runtime-marked calls (see [`ColdkeyFeeCallFilter`]).
///
/// The storage it reads (`RealPaysFee` and matching `Proxies` definitions, at most
/// [`MAX_REAL_PAYS_FEE_PROXY_DEPTH`] hops each, or one `Owner` key; the two paths are
/// mutually exclusive in cost) is budgeted once in [`ChargeTransactionPaymentWrapper`]'s
/// `weight`. A repeated lookup of the same keys within one transaction is served from the
/// storage overlay.
pub(crate) fn resolve_sponsored_fee_payer<T>(
    call: &RuntimeCallOf<T>,
    signer: &AccountIdOf<T>,
) -> Option<AccountIdOf<T>>
where
    T: pallet_proxy::Config
        + pallet_utility::Config
        + pallet_subtensor::Config
        + ColdkeyFeeCallFilter<RuntimeCallOf<T>>,
    RuntimeCallOf<T>: IsSubType<pallet_proxy::Call<T>> + IsSubType<pallet_utility::Call<T>>,
{
    resolve_real_fee_payer::<T>(call, signer)
        .or_else(|| extract_coldkey_fee_payer::<T>(call, signer))
}

/// Resolve the real account, optional forced proxy type, and inner call of an ordinary
/// `proxy`. `proxy_announced` does not participate in fee propagation.
fn resolve_proxy_call<T>(
    call: &RuntimeCallOf<T>,
) -> Option<(AccountIdOf<T>, Option<T::ProxyType>, &RuntimeCallOf<T>)>
where
    T: pallet_proxy::Config + ColdkeyFeeCallFilter<RuntimeCallOf<T>>,
    RuntimeCallOf<T>: IsSubType<pallet_proxy::Call<T>>,
{
    match T::unwrap_deposit_guard(call).is_sub_type()? {
        pallet_proxy::Call::proxy {
            real,
            force_proxy_type,
            call,
        } => {
            let real = LookupOf::<T>::lookup(real.clone()).ok()?;
            Some((real, force_proxy_type.clone(), call.as_ref().into_ref()))
        }
        _ => None,
    }
}

/// Mirror `Proxy::do_proxy`'s origin filter for one proxy type.
///
/// Restricted proxies get the same admin-call denials as dispatch (`add_proxy` /
/// `remove_proxies` / `set_real_pays_fee(true)` / `announce`, …); every other call
/// goes through `proxy_type.filter`.
fn proxy_type_allows_call<T>(
    proxy_type: &T::ProxyType,
    call: &<T as pallet_proxy::Config>::RuntimeCall,
) -> bool
where
    T: pallet_proxy::Config,
{
    match call.is_sub_type() {
        Some(pallet_proxy::Call::add_proxy {
            proxy_type: added, ..
        })
        | Some(pallet_proxy::Call::remove_proxy {
            proxy_type: added, ..
        }) if !proxy_type.is_superset(added) => false,
        Some(pallet_proxy::Call::set_real_pays_fee { pays_fee: true, .. })
            if *proxy_type != T::ProxyType::default() =>
        {
            false
        }
        _ => proxy_type.filter(call),
    }
}

/// Re-apply `proxy_type`'s dispatch filter to `call` and, when `call` is a
/// utility or proxy wrapper, to every child (bounded). Recipient-guard
/// allow-lists admit `batch_all` by variant while dispatch still filters each
/// child; fee sponsorship must do the same for batches, `as_derivative`,
/// `if_else`, and nested proxies, and deny `with_weight` / `dispatch_as*`, or
/// a restricted delegate can bill `real` for guaranteed failures.
fn proxy_type_allows_call_tree<T>(
    proxy_type: &T::ProxyType,
    call: &RuntimeCallOf<T>,
    depth: u32,
) -> bool
where
    T: pallet_proxy::Config + pallet_utility::Config + ColdkeyFeeCallFilter<RuntimeCallOf<T>>,
    RuntimeCallOf<T>: IsSubType<pallet_proxy::Call<T>> + IsSubType<pallet_utility::Call<T>>,
{
    if depth > MAX_FEE_SPONSORSHIP_BATCH_DEPTH {
        return false;
    }
    let proxy_call = <T as pallet_proxy::Config>::RuntimeCall::from_ref(call);
    if !proxy_type_allows_call::<T>(proxy_type, proxy_call) {
        return false;
    }
    if let Some(proxy_inner) =
        <RuntimeCallOf<T> as IsSubType<pallet_proxy::Call<T>>>::is_sub_type(call)
    {
        return match proxy_inner {
            pallet_proxy::Call::proxy { call: child, .. }
            | pallet_proxy::Call::proxy_announced { call: child, .. } => {
                let child: &RuntimeCallOf<T> = child.as_ref().into_ref();
                proxy_type_allows_call_tree::<T>(proxy_type, child, depth.saturating_add(1))
            }
            _ => true,
        };
    }
    match call.is_sub_type() {
        Some(
            pallet_utility::Call::batch { calls }
            | pallet_utility::Call::batch_all { calls }
            | pallet_utility::Call::force_batch { calls },
        ) => calls.iter().all(|child| {
            let child: &RuntimeCallOf<T> = child.into_ref();
            proxy_type_allows_call_tree::<T>(proxy_type, child, depth.saturating_add(1))
        }),
        Some(
            pallet_utility::Call::as_derivative { call: child, .. }
            | pallet_utility::Call::as_safe_derivative { call: child, .. }
            | pallet_utility::Call::as_protected_derivative { call: child, .. },
        ) => {
            let child: &RuntimeCallOf<T> = child.as_ref().into_ref();
            proxy_type_allows_call_tree::<T>(proxy_type, child, depth.saturating_add(1))
        }
        Some(pallet_utility::Call::if_else { main, fallback }) => {
            let main: &RuntimeCallOf<T> = main.as_ref().into_ref();
            let fallback: &RuntimeCallOf<T> = fallback.as_ref().into_ref();
            proxy_type_allows_call_tree::<T>(proxy_type, main, depth.saturating_add(1))
                && proxy_type_allows_call_tree::<T>(proxy_type, fallback, depth.saturating_add(1))
        }
        // Root-only utility wrappers (`with_weight`, `dispatch_as*`) always fail `BadOrigin`
        // under a proxy's signed origin; deny fee sponsorship for any other utility variant.
        Some(_) => false,
        None => true,
    }
}

/// A delegate may redirect fees to `real` only when it holds a zero-delay proxy whose
/// filter permits `inner_call` (mirroring `Proxy::proxy` admission, including the
/// recursive batch-child filter dispatch applies). Otherwise a leaked
/// low-permission key could spam filtered or unannounced calls and still bill
/// `real` after `CallFiltered` / `NotProxy` / `Unannounced`.
fn proxy_allows_fee_sponsorship<T>(
    real: &AccountIdOf<T>,
    delegate: &AccountIdOf<T>,
    force_proxy_type: Option<T::ProxyType>,
    inner_call: &RuntimeCallOf<T>,
) -> bool
where
    T: pallet_proxy::Config + pallet_utility::Config + ColdkeyFeeCallFilter<RuntimeCallOf<T>>,
    RuntimeCallOf<T>: IsSubType<pallet_proxy::Call<T>> + IsSubType<pallet_utility::Call<T>>,
{
    let Ok(def) = pallet_proxy::Pallet::<T>::find_proxy(real, delegate, force_proxy_type) else {
        return false;
    };
    if !def.delay.is_zero() {
        return false;
    }
    proxy_type_allows_call_tree::<T>(&def.proxy_type, inner_call, 0)
}

/// Determine who should pay the transaction fee for a proxy call.
///
/// Follow at most three proxy levels, retaining the nearest opted-in real.
/// A homogeneous batch of proxies can supply the final level; lookup never
/// descends into its items. Every hop requires RealPaysFee for its delegate
/// and a zero-delay proxy whose type filter permits that hop's inner call.
///
/// Returns `None` if the signer should pay (no RealPaysFee opt-in, or the
/// first hop is not an authorized zero-delay proxy for its inner call).
fn resolve_real_fee_payer<T>(
    call: &RuntimeCallOf<T>,
    signer: &AccountIdOf<T>,
) -> Option<AccountIdOf<T>>
where
    T: pallet_proxy::Config + pallet_utility::Config + ColdkeyFeeCallFilter<RuntimeCallOf<T>>,
    RuntimeCallOf<T>: IsSubType<pallet_proxy::Call<T>> + IsSubType<pallet_utility::Call<T>>,
{
    let (mut real, force_proxy_type, mut inner_call) = resolve_proxy_call::<T>(call)?;

    if !pallet_proxy::Pallet::<T>::is_real_pays_fee(&real, signer) {
        return None;
    }
    if !proxy_allows_fee_sponsorship::<T>(&real, signer, force_proxy_type, inner_call) {
        return None;
    }

    for _ in 1..MAX_REAL_PAYS_FEE_PROXY_DEPTH {
        let Some((inner_real, next_force, next_call)) = resolve_proxy_call::<T>(inner_call) else {
            return resolve_batch_proxy_payer::<T>(inner_call, &real).or(Some(real));
        };
        if !pallet_proxy::Pallet::<T>::is_real_pays_fee(&inner_real, &real) {
            break;
        }
        if !proxy_allows_fee_sponsorship::<T>(&inner_real, &real, next_force, next_call) {
            break;
        }

        real = inner_real;
        inner_call = next_call;
    }

    Some(real)
}

/// Check if an inner call is a batch where ALL items are proxy calls with the same real
/// account, that real account has opted in to pay, and the outer real holds a zero-delay
/// proxy for that real whose type filter permits each item's inner call.
/// `outer_real` is used as the implicit delegate for `proxy` calls within the batch.
///
/// The `Proxies` definition is resolved once for the common `(real, outer_real,
/// force_proxy_type)` and reused for every item's filter check so fee weight stays
/// bounded by hop count rather than batch length.
fn resolve_batch_proxy_payer<T>(
    inner_call: &RuntimeCallOf<T>,
    outer_real: &AccountIdOf<T>,
) -> Option<AccountIdOf<T>>
where
    T: pallet_proxy::Config + pallet_utility::Config + ColdkeyFeeCallFilter<RuntimeCallOf<T>>,
    RuntimeCallOf<T>: IsSubType<pallet_proxy::Call<T>> + IsSubType<pallet_utility::Call<T>>,
{
    let calls: &Vec<<T as pallet_utility::Config>::RuntimeCall> = match inner_call.is_sub_type()? {
        pallet_utility::Call::batch { calls }
        | pallet_utility::Call::batch_all { calls }
        | pallet_utility::Call::force_batch { calls } => calls,
        _ => return None,
    };

    if calls.is_empty() {
        return None;
    }

    let mut common_real: Option<AccountIdOf<T>> = None;
    // One Proxies lookup for the whole homogeneous batch; later items only
    // re-check filters against the shared definition.
    let mut shared_proxy_type: Option<T::ProxyType> = None;
    let mut shared_force: Option<Option<T::ProxyType>> = None;

    for call in calls.iter() {
        let call_ref: &RuntimeCallOf<T> = call.into_ref();
        let (inner_real, force_proxy_type, proxied_call) = resolve_proxy_call::<T>(call_ref)?;

        match &common_real {
            None => {
                // Every item must have the same real and implicit delegate, so one
                // RealPaysFee + Proxies read covers the entire batch.
                if !pallet_proxy::Pallet::<T>::is_real_pays_fee(&inner_real, outer_real) {
                    return None;
                }
                let Ok(def) = pallet_proxy::Pallet::<T>::find_proxy(
                    &inner_real,
                    outer_real,
                    force_proxy_type.clone(),
                ) else {
                    return None;
                };
                if !def.delay.is_zero() {
                    return None;
                }
                if !proxy_type_allows_call_tree::<T>(&def.proxy_type, proxied_call, 0) {
                    return None;
                }
                shared_proxy_type = Some(def.proxy_type);
                shared_force = Some(force_proxy_type);
                common_real = Some(inner_real);
            }
            // All items must share the same real account and forced proxy type so
            // the shared definition remains the one dispatch would select.
            Some(existing) if *existing != inner_real => return None,
            Some(_) => {
                if shared_force.as_ref() != Some(&force_proxy_type) {
                    return None;
                }
                let shared = shared_proxy_type.as_ref()?;
                if !proxy_type_allows_call_tree::<T>(shared, proxied_call, 0) {
                    return None;
                }
            }
        }
    }

    common_real
}

/// Determine the coldkey that should pay the fee when a hotkey is the origin.
///
/// Returns `Some(coldkey)` only when the call is runtime-marked as coldkey-paid
/// (via [`ColdkeyFeeCallFilter`]) and the signer (hotkey) has an owner. The coldkey
/// covers the protocol fee only; the signer-chosen tip is dropped by the wrapper
/// (see `validate`) so a hotkey cannot spend coldkey funds through the tip. Returns
/// `None` otherwise, so the signer pays.
fn extract_coldkey_fee_payer<T>(
    call: &RuntimeCallOf<T>,
    signer: &AccountIdOf<T>,
) -> Option<AccountIdOf<T>>
where
    T: pallet_subtensor::Config + ColdkeyFeeCallFilter<RuntimeCallOf<T>>,
{
    if !T::charges_coldkey(call) {
        return None;
    }

    pallet_subtensor::Pallet::<T>::maybe_coldkey_for_hotkey(signer)
}

impl<
    T: Config
        + pallet_proxy::Config
        + pallet_utility::Config
        + pallet_subtensor::Config
        + pallet_sudo::Config,
    const AUTHORIZED: bool,
> ChargeTransactionPaymentWrapper<T, AUTHORIZED>
where
    RuntimeCallOf<T>: IsSubType<pallet_proxy::Call<T>> + IsSubType<pallet_utility::Call<T>>,
    T: ColdkeyFeeCallFilter<RuntimeCallOf<T>>,
    RuntimeOriginOf<T>: AsSystemOriginSigner<AccountIdOf<T>> + Clone,
{
    /// Whether the transaction is signed by the sudo key.
    ///
    /// One read of a single storage value, made only for Operational calls;
    /// `SudoTransactionExtension` reads the same key for top-level `Sudo` calls.
    fn is_sudo_signer(origin: &RuntimeOriginOf<T>) -> bool {
        let Some(signer) = origin.as_system_origin_signer() else {
            return false;
        };
        pallet_sudo::Key::<T>::get().is_some_and(|key| &key == signer)
    }
}

impl<
    T: Config
        + pallet_proxy::Config
        + pallet_utility::Config
        + pallet_subtensor::Config
        + pallet_sudo::Config,
    const AUTHORIZED: bool,
> TransactionExtension<RuntimeCallOf<T>> for ChargeTransactionPaymentWrapper<T, AUTHORIZED>
where
    RuntimeCallOf<T>: Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo>
        + IsSubType<pallet_proxy::Call<T>>
        + IsSubType<pallet_utility::Call<T>>,
    T: ColdkeyFeeCallFilter<RuntimeCallOf<T>>
        + FeeWeightDiscount<RuntimeCallOf<T>>
        + GasPaidExecution<RuntimeCallOf<T>>,
    BalanceOf<T>: Zero + Send + Sync,
    RuntimeOriginOf<T>: AsSystemOriginSigner<AccountIdOf<T>>
        + Clone
        + From<frame_system::RawOrigin<AccountIdOf<T>>>,
{
    const IDENTIFIER: &'static str = "ChargeTransactionPaymentWrapper";
    type Implicit = ();
    type Val = Val<T>;
    type Pre = (Pre<T>, Weight, Weight, Option<Weight>);

    fn weight(&self, call: &RuntimeCallOf<T>) -> Weight {
        // Up to three RealPaysFee consent reads and three Proxies definition reads (filter /
        // delay checks across at most three hops). A homogeneous proxy batch reuses one
        // Proxies definition for every item, so batch length does not add storage reads.
        // Margin covers a final batch shape check and the sudo key read for Operational
        // calls (never proxy or batch; both are declared Normal).
        self.inner
            .weight(call)
            .saturating_add(T::DbWeight::get().reads(8))
            .saturating_add(T::fee_discount_overhead(call))
    }

    fn validate(
        &self,
        origin: DispatchOriginOf<RuntimeCallOf<T>>,
        call: &RuntimeCallOf<T>,
        info: &DispatchInfoOf<RuntimeCallOf<T>>,
        len: usize,
        self_implicit: Self::Implicit,
        inherited_implication: &impl Implication,
        source: TransactionSource,
    ) -> ValidateResult<Self::Val, RuntimeCallOf<T>> {
        // The Operational priority is reserved for the sudo key. A call's dispatch class is
        // fixed per call and says nothing about whether the signer may use it, since most
        // Operational calls check their origin only at dispatch. Any other signer gets the
        // normal base priority, whatever the class of its call.
        let overridden_priority = {
            let base: TransactionPriority = match info.class {
                DispatchClass::Operational if Self::is_sudo_signer(&origin) => {
                    OPERATIONAL_DISPATCH_PRIORITY
                }
                DispatchClass::Normal | DispatchClass::Mandatory | DispatchClass::Operational => {
                    NORMAL_DISPATCH_BASE_PRIORITY
                }
            };
            base.saturated_into::<TransactionPriority>()
        };

        // Resolve the fee payer. A proxy `RealPaysFee` opt-in takes precedence; otherwise an
        // owned hotkey's coldkey pays for allow-listed calls. Whenever the payer is not the
        // signer, only the protocol fee is redirected — the signer-chosen tip is dropped. A tip
        // does not buy priority in this wrapper (priority is overridden above), and billing it
        // to another account would let the signer spend that account's funds without limit,
        // regardless of what the proxy type allows. Only a self-paying signer keeps its tip.
        let sponsor = origin
            .as_system_origin_signer()
            .and_then(|signer| resolve_sponsored_fee_payer::<T>(call, signer));
        let (fee_origin, tip) = if let Some(payer) = sponsor {
            (frame_system::RawOrigin::Signed(payer).into(), Zero::zero())
        } else {
            (origin.clone(), self.inner.tip())
        };

        // Under EC freeze, classical (and frozen P-384 / unregistered V1) signers
        // keep access to non-value calls, so a forged old key must not be allowed
        // to burn a victim's balance via tips.
        if !tip.is_zero() && T::classical_freeze_active() {
            return Err(InvalidTransaction::Payment.into());
        }

        let fee_info = fee_dispatch_info(info, T::fee_weight_discount(call, info));
        let (mut valid_transaction, val, _fee_origin) = ChargeTransactionPayment::<T>::from(tip)
            .validate(
                fee_origin,
                call,
                &fee_info,
                len,
                self_implicit,
                inherited_implication,
                source,
            )?;

        valid_transaction.priority = overridden_priority;

        // Always return the original origin so the actual signer remains
        // the origin for dispatch and all subsequent extensions.
        Ok((valid_transaction, val, origin))
    }

    fn prepare(
        self,
        val: Self::Val,
        origin: &DispatchOriginOf<RuntimeCallOf<T>>,
        call: &RuntimeCallOf<T>,
        info: &DispatchInfoOf<RuntimeCallOf<T>>,
        len: usize,
    ) -> Result<Self::Pre, TransactionValidityError> {
        if T::classical_freeze_active() && matches!(&val, Val::Charge { tip, .. } if !tip.is_zero())
        {
            return Err(InvalidTransaction::Payment.into());
        }
        let discount = T::fee_weight_discount(call, info);
        let fee_info = fee_dispatch_info(info, discount);
        // EVM gas covers execution, not native account authorization.
        let retained = ((AUTHORIZED || T::retains_authorization_fee())
            && T::gas_paid_execution(call))
        .then_some(info.extension_weight);
        let pre = self.inner.prepare(val, origin, call, &fee_info, len)?;
        Ok((pre, discount, T::fee_refund_discount(call), retained))
    }

    fn metadata() -> Vec<TransactionExtensionMetadata> {
        <ChargeTransactionPayment<T> as TransactionExtension<RuntimeCallOf<T>>>::metadata()
    }

    fn post_dispatch_details(
        pre: Self::Pre,
        info: &DispatchInfoOf<RuntimeCallOf<T>>,
        post_info: &PostDispatchInfoOf<RuntimeCallOf<T>>,
        len: usize,
        result: &DispatchResult,
    ) -> Result<Weight, TransactionValidityError> {
        let (pre, discount, refund_discount, retained) = pre;
        let mut fee_info = fee_dispatch_info(info, discount);
        // Cap the fee at its discounted declaration, retaining normal refunds when
        // actual work costs less. Do not modify the execution post-info: CheckWeight
        // must still see the full scan, including work beyond four hotkeys.
        let actual_weight = post_info.calc_actual_weight(info);
        // A fixed compatibility credit must survive inner refunds. Never apply
        // it to extension charges or turn an allowance cap into a flat subsidy.
        let actual_discount =
            refund_discount.min(actual_weight.saturating_sub(info.extension_weight));
        let mut fee_post_info = PostDispatchInfo {
            actual_weight: Some(
                actual_weight
                    .saturating_sub(actual_discount)
                    .min(fee_info.total_weight()),
            ),
            pays_fee: post_info.pays_fee,
        };
        if post_info.pays_fee == Pays::No
            && let Some(weight) = retained
        {
            // Gas replaces EVM execution weight, not the native envelope or its
            // authentication. Retain base/length/extension fees, but never bill
            // the gas-backed call weight twice. Execution post-info is untouched.
            fee_info.call_weight = Weight::zero();
            fee_info.extension_weight = weight;
            fee_info.pays_fee = Pays::Yes;
            fee_post_info = PostDispatchInfo {
                actual_weight: Some(weight),
                pays_fee: Pays::Yes,
            };
        }
        <ChargeTransactionPayment<T> as TransactionExtension<RuntimeCallOf<T>>>::post_dispatch_details(
            pre,
            &fee_info,
            &fee_post_info,
            len,
            result,
        )
    }

    fn bare_validate(
        call: &RuntimeCallOf<T>,
        info: &DispatchInfoOf<RuntimeCallOf<T>>,
        len: usize,
    ) -> TransactionValidity {
        <ChargeTransactionPayment<T> as TransactionExtension<RuntimeCallOf<T>>>::bare_validate(
            call, info, len,
        )
    }

    fn bare_validate_and_prepare(
        call: &RuntimeCallOf<T>,
        info: &DispatchInfoOf<RuntimeCallOf<T>>,
        len: usize,
    ) -> Result<(), TransactionValidityError> {
        <ChargeTransactionPayment<T> as TransactionExtension<RuntimeCallOf<T>>>::bare_validate_and_prepare(
            call, info, len,
        )
    }

    fn bare_post_dispatch(
        info: &DispatchInfoOf<RuntimeCallOf<T>>,
        post_info: &mut PostDispatchInfoOf<RuntimeCallOf<T>>,
        len: usize,
        result: &DispatchResult,
    ) -> Result<(), TransactionValidityError> {
        <ChargeTransactionPayment<T> as TransactionExtension<RuntimeCallOf<T>>>::bare_post_dispatch(
            info, post_info, len, result,
        )
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::ChargeTransactionPaymentWrapper;
    use crate::{
        BuildStorage, NORMAL_DISPATCH_BASE_PRIORITY, OPERATIONAL_DISPATCH_PRIORITY, Proxy, Runtime,
        RuntimeCall, RuntimeGenesisConfig, RuntimeOrigin, System, SystemCall,
    };
    use frame_support::{
        assert_ok,
        dispatch::{DispatchClass, DispatchInfo, GetDispatchInfo, Pays},
    };
    use pallet_subtensor_proxy as pallet_proxy;
    use pallet_subtensor_utility as pallet_utility;
    use pallet_transaction_payment::Val;
    use sp_runtime::Saturating;
    use sp_runtime::traits::{
        AsSystemOriginSigner, DispatchTransaction, Dispatchable, TransactionExtension,
        TxBaseImplication,
    };
    use sp_runtime::transaction_validity::{
        InvalidTransaction, TransactionSource, TransactionValidityError, ValidTransaction,
    };
    use subtensor_runtime_common::{AccountId, NetUid, ProxyType, TaoBalance};

    const SIGNER: [u8; 32] = [1_u8; 32];
    const REAL_A: [u8; 32] = [2_u8; 32];
    const REAL_B: [u8; 32] = [3_u8; 32];
    const OTHER: [u8; 32] = [4_u8; 32];
    const BALANCE: TaoBalance = TaoBalance::new(1_000_000_000_000_u64);

    fn new_test_ext() -> sp_io::TestExternalities {
        sp_tracing::try_init_simple();
        let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig {
            balances: pallet_balances::GenesisConfig {
                balances: vec![
                    (AccountId::from(SIGNER), BALANCE),
                    (AccountId::from(REAL_A), BALANCE),
                    (AccountId::from(REAL_B), BALANCE),
                    (AccountId::from(OTHER), BALANCE),
                ],
                dev_accounts: None,
            },
            ..Default::default()
        }
        .build_storage()
        .unwrap()
        .into();
        ext.execute_with(|| System::set_block_number(1));
        ext
    }

    fn signer() -> AccountId {
        AccountId::from(SIGNER)
    }
    fn real_a() -> AccountId {
        AccountId::from(REAL_A)
    }
    fn real_b() -> AccountId {
        AccountId::from(REAL_B)
    }
    fn other() -> AccountId {
        AccountId::from(OTHER)
    }

    // -- Call builders --

    fn call_remark() -> RuntimeCall {
        RuntimeCall::System(SystemCall::remark {
            remark: vec![1, 2, 3],
        })
    }

    fn call_set_weights() -> RuntimeCall {
        RuntimeCall::SubtensorModule(pallet_subtensor::Call::set_weights {
            netuid: NetUid::from(1),
            dests: vec![0],
            weights: vec![1],
            version_key: 0,
        })
    }

    fn call_commit_weights() -> RuntimeCall {
        RuntimeCall::SubtensorModule(pallet_subtensor::Call::commit_weights {
            netuid: NetUid::from(1),
            commit_hash: sp_core::H256::zero(),
        })
    }

    fn proxy_call(real: AccountId, inner: RuntimeCall) -> RuntimeCall {
        RuntimeCall::Proxy(pallet_proxy::Call::proxy {
            real: real.into(),
            force_proxy_type: None,
            call: Box::new(inner),
        })
    }

    fn proxy_announced_call(
        delegate: AccountId,
        real: AccountId,
        inner: RuntimeCall,
    ) -> RuntimeCall {
        RuntimeCall::Proxy(pallet_proxy::Call::proxy_announced {
            delegate: delegate.into(),
            real: real.into(),
            force_proxy_type: None,
            call: Box::new(inner),
        })
    }

    fn batch_call(calls: Vec<RuntimeCall>) -> RuntimeCall {
        RuntimeCall::Utility(pallet_utility::Call::batch { calls })
    }

    fn batch_all_call(calls: Vec<RuntimeCall>) -> RuntimeCall {
        RuntimeCall::Utility(pallet_utility::Call::batch_all { calls })
    }

    fn force_batch_call(calls: Vec<RuntimeCall>) -> RuntimeCall {
        RuntimeCall::Utility(pallet_utility::Call::force_batch { calls })
    }

    fn as_derivative_call(index: u16, inner: RuntimeCall) -> RuntimeCall {
        RuntimeCall::Utility(pallet_utility::Call::as_derivative {
            index,
            call: Box::new(inner),
        })
    }

    fn if_else_call(main: RuntimeCall, fallback: RuntimeCall) -> RuntimeCall {
        RuntimeCall::Utility(pallet_utility::Call::if_else {
            main: Box::new(main),
            fallback: Box::new(fallback),
        })
    }

    fn with_weight_call(inner: RuntimeCall) -> RuntimeCall {
        RuntimeCall::Utility(pallet_utility::Call::with_weight {
            call: Box::new(inner),
            weight: frame_support::weights::Weight::from_parts(1, 1),
        })
    }

    fn call_transfer() -> RuntimeCall {
        use sp_runtime::MultiAddress;
        RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
            dest: MultiAddress::Id(other()),
            value: 1u64.into(),
        })
    }

    /// First-spend deposit ceiling: `batch_all([check_registration_deposit, inner])`.
    fn deposit_guarded(inner: RuntimeCall) -> RuntimeCall {
        RuntimeCall::Utility(pallet_utility::Call::batch_all {
            calls: vec![
                RuntimeCall::HashedAccounts(
                    pallet_hashed_accounts::Call::check_registration_deposit {
                        max_deposit: TaoBalance::new(0),
                    },
                ),
                inner,
            ],
        })
    }

    // -- Setup helpers --

    fn add_proxy(real: &AccountId, delegate: &AccountId) {
        add_proxy_of(real, delegate, ProxyType::Any);
    }

    fn add_proxy_of(real: &AccountId, delegate: &AccountId, proxy_type: ProxyType) {
        add_proxy_of_with_delay(real, delegate, proxy_type, 0);
    }

    fn add_proxy_of_with_delay(
        real: &AccountId,
        delegate: &AccountId,
        proxy_type: ProxyType,
        delay: u32,
    ) {
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(real.clone()),
            delegate.clone().into(),
            proxy_type,
            delay.into(),
        ));
    }

    fn proxy_call_forced(
        real: AccountId,
        force_proxy_type: Option<ProxyType>,
        inner: RuntimeCall,
    ) -> RuntimeCall {
        RuntimeCall::Proxy(pallet_proxy::Call::proxy {
            real: real.into(),
            force_proxy_type,
            call: Box::new(inner),
        })
    }

    fn enable_real_pays_fee(real: &AccountId, delegate: &AccountId) {
        assert_ok!(Proxy::set_real_pays_fee(
            RuntimeOrigin::signed(real.clone()),
            delegate.clone().into(),
            true,
        ));
    }

    // -- Validate helpers --

    fn validate_call(
        origin: RuntimeOrigin,
        call: &RuntimeCall,
    ) -> Result<(ValidTransaction, Val<Runtime>), TransactionValidityError> {
        validate_call_with_info(origin, call, &call.get_dispatch_info())
    }

    fn validate_call_with_info(
        origin: RuntimeOrigin,
        call: &RuntimeCall,
        info: &DispatchInfo,
    ) -> Result<(ValidTransaction, Val<Runtime>), TransactionValidityError> {
        let ext = ChargeTransactionPaymentWrapper::<Runtime>::new(TaoBalance::new(0));
        let (valid_tx, val, _origin) = ext.validate(
            origin,
            call,
            info,
            100,
            (),
            &TxBaseImplication(()),
            TransactionSource::External,
        )?;
        Ok((valid_tx, val))
    }

    /// Extract the fee payer from the validate result.
    fn fee_payer(val: &Val<Runtime>) -> AccountId {
        match val {
            Val::Charge { who, .. } => who.clone(),
            _ => panic!("expected Val::Charge"),
        }
    }

    // ============================================================
    // Case 0: Non-proxy calls
    // ============================================================

    #[test]
    fn non_proxy_call_charges_signer() {
        new_test_ext().execute_with(|| {
            let call = call_remark();
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    // ============================================================
    // Case 1: Simple proxy (1 level)
    // ============================================================

    #[test]
    fn simple_proxy_charges_real_when_opted_in() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_a(), &signer());
            enable_real_pays_fee(&real_a(), &signer());

            let call = proxy_call(real_a(), call_remark());
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_a());
        });
    }

    #[test]
    fn simple_proxy_charges_signer_when_not_opted_in() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_a(), &signer());
            // No enable_real_pays_fee

            let call = proxy_call(real_a(), call_remark());
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    #[test]
    fn proxy_announced_always_charges_signer() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_a(), &real_b());
            enable_real_pays_fee(&real_a(), &real_b());

            // Fee propagation intentionally ignores proxy_announced; signer always pays.
            let call = proxy_announced_call(real_b(), real_a(), call_remark());
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    /// A delegate carries a shielded transaction for its real with
    /// `Proxy::proxy(real, submit_encrypted)`. With `RealPaysFee` the real pays the
    /// carrier fee, the delegate pays nothing, and even a narrow proxy type
    /// dispatches the carrier successfully as the real.
    #[test]
    fn proxied_shield_carrier_charges_real_and_dispatches_for_narrow_proxy() {
        use frame_support::pallet_prelude::BoundedVec;

        new_test_ext().execute_with(|| {
            add_proxy_of(&real_a(), &signer(), ProxyType::SmallTransfer);
            enable_real_pays_fee(&real_a(), &signer());

            let carrier = RuntimeCall::MevShield(pallet_shield::Call::submit_encrypted {
                ciphertext: BoundedVec::truncate_from(vec![0xAA; 256]),
            });
            let call = proxy_call(real_a(), carrier);
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_a());

            let info = call.get_dispatch_info();
            let real_before = pallet_balances::Pallet::<Runtime>::free_balance(real_a());
            let signer_before = pallet_balances::Pallet::<Runtime>::free_balance(signer());
            let ext = ChargeTransactionPaymentWrapper::<Runtime>::new(TaoBalance::new(0));
            let post_info = ext
                .test_run(
                    RuntimeOrigin::signed(signer()),
                    &call,
                    &info,
                    100,
                    0,
                    |origin| call.clone().dispatch(origin),
                )
                .unwrap()
                .unwrap();

            assert_eq!(
                pallet_proxy::LastCallResult::<Runtime>::get(real_a()),
                Some(Ok(()))
            );
            let fee = pallet_transaction_payment::Pallet::<Runtime>::compute_actual_fee(
                100,
                &info,
                &post_info,
                TaoBalance::new(0),
            );
            assert!(fee > TaoBalance::new(0));
            assert_eq!(
                real_before
                    .saturating_sub(pallet_balances::Pallet::<Runtime>::free_balance(real_a())),
                fee
            );
            assert_eq!(
                pallet_balances::Pallet::<Runtime>::free_balance(signer()),
                signer_before
            );
        });
    }

    // ============================================================
    // Case 2: Nested proxy (2 levels)
    // ============================================================

    #[test]
    fn nested_proxy_charges_inner_real_when_both_opted_in() {
        new_test_ext().execute_with(|| {
            // Chain: signer → real_b → real_a
            add_proxy(&real_b(), &signer());
            enable_real_pays_fee(&real_b(), &signer());
            add_proxy(&real_a(), &real_b());
            enable_real_pays_fee(&real_a(), &real_b());

            let call = proxy_call(real_b(), proxy_call(real_a(), call_remark()));
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_a());
        });
    }

    #[test]
    fn nested_proxy_charges_outer_real_when_only_outer_opted_in() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            enable_real_pays_fee(&real_b(), &signer());
            add_proxy(&real_a(), &real_b());
            // No enable_real_pays_fee for A→B

            let call = proxy_call(real_b(), proxy_call(real_a(), call_remark()));
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_b());
        });
    }

    #[test]
    fn nested_proxy_charges_signer_when_neither_opted_in() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            add_proxy(&real_a(), &real_b());
            // No enable_real_pays_fee at all

            let call = proxy_call(real_b(), proxy_call(real_a(), call_remark()));
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    #[test]
    fn nested_proxy_charges_signer_when_only_inner_opted_in() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            // No enable_real_pays_fee for B→signer
            add_proxy(&real_a(), &real_b());
            enable_real_pays_fee(&real_a(), &real_b());

            let call = proxy_call(real_b(), proxy_call(real_a(), call_remark()));
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            // Outer RealPaysFee not set → signer pays (inner opt-in is irrelevant)
            assert_eq!(fee_payer(&val), signer());
        });
    }

    // ============================================================
    // Case 3: Batch of proxy calls
    // ============================================================

    #[test]
    fn batch_charges_inner_real_when_all_opted_in() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            enable_real_pays_fee(&real_b(), &signer());
            add_proxy(&real_a(), &real_b());
            enable_real_pays_fee(&real_a(), &real_b());

            let batch = batch_call(vec![
                proxy_call(real_a(), call_remark()),
                proxy_call(real_a(), call_remark()),
            ]);
            let call = proxy_call(real_b(), batch);
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_a());
        });
    }

    #[test]
    fn batch_all_charges_inner_real_when_all_opted_in() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            enable_real_pays_fee(&real_b(), &signer());
            add_proxy(&real_a(), &real_b());
            enable_real_pays_fee(&real_a(), &real_b());

            let batch = batch_all_call(vec![
                proxy_call(real_a(), call_remark()),
                proxy_call(real_a(), call_remark()),
            ]);
            let call = proxy_call(real_b(), batch);
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_a());
        });
    }

    #[test]
    fn force_batch_charges_inner_real_when_all_opted_in() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            enable_real_pays_fee(&real_b(), &signer());
            add_proxy(&real_a(), &real_b());
            enable_real_pays_fee(&real_a(), &real_b());

            let batch = force_batch_call(vec![
                proxy_call(real_a(), call_remark()),
                proxy_call(real_a(), call_remark()),
            ]);
            let call = proxy_call(real_b(), batch);
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_a());
        });
    }

    #[test]
    fn batch_charges_outer_real_when_only_outer_opted_in() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            enable_real_pays_fee(&real_b(), &signer());
            add_proxy(&real_a(), &real_b());
            // No enable_real_pays_fee for A→B

            let batch = batch_call(vec![
                proxy_call(real_a(), call_remark()),
                proxy_call(real_a(), call_remark()),
            ]);
            let call = proxy_call(real_b(), batch);
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_b());
        });
    }

    #[test]
    fn batch_charges_outer_real_when_mixed_inner_reals() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            enable_real_pays_fee(&real_b(), &signer());
            add_proxy(&real_a(), &real_b());
            enable_real_pays_fee(&real_a(), &real_b());
            add_proxy(&other(), &real_b());
            enable_real_pays_fee(&other(), &real_b());

            // Different inner reals → can't push deeper
            let batch = batch_call(vec![
                proxy_call(real_a(), call_remark()),
                proxy_call(other(), call_remark()),
            ]);
            let call = proxy_call(real_b(), batch);
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_b());
        });
    }

    #[test]
    fn batch_charges_outer_real_when_non_proxy_in_batch() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            enable_real_pays_fee(&real_b(), &signer());

            // A non-proxy batch item prevents further fee propagation.
            let batch = batch_call(vec![proxy_call(real_a(), call_remark()), call_remark()]);
            let call = proxy_call(real_b(), batch);
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_b());
        });
    }

    #[test]
    fn batch_charges_outer_real_when_empty() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            enable_real_pays_fee(&real_b(), &signer());

            let batch = batch_call(vec![]);
            let call = proxy_call(real_b(), batch);
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_b());
        });
    }

    #[test]
    fn batch_charges_outer_real_when_inner_real_not_opted_in() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            enable_real_pays_fee(&real_b(), &signer());
            add_proxy(&real_a(), &real_b());
            // real_a has NOT opted in to pay for real_b

            // Even with same real in all batch items, if RealPaysFee<A, B> not set → outer_real pays
            let batch = batch_call(vec![
                proxy_call(real_a(), call_remark()),
                proxy_call(real_a(), call_remark()),
            ]);
            let call = proxy_call(real_b(), batch);
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_b());
        });
    }

    // ============================================================
    // Three-level proxy chains and propagation boundaries
    // ============================================================

    #[test]
    fn three_level_proxy_charges_deepest_real() {
        new_test_ext().execute_with(|| {
            for (real, delegate) in [
                (real_b(), signer()),
                (real_a(), real_b()),
                (other(), real_a()),
            ] {
                add_proxy(&real, &delegate);
                enable_real_pays_fee(&real, &delegate);
            }

            let call = proxy_call(
                real_b(),
                proxy_call(real_a(), proxy_call(other(), call_remark())),
            );
            let (_, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), other());
        });
    }

    #[test]
    fn three_level_proxy_requires_consent_at_every_hop() {
        for (consent, expected) in [
            ([false, false, false], signer()),
            ([false, false, true], signer()),
            ([false, true, false], signer()),
            ([false, true, true], signer()),
            ([true, false, false], real_b()),
            ([true, false, true], real_b()),
            ([true, true, false], real_a()),
            ([true, true, true], other()),
        ] {
            new_test_ext().execute_with(|| {
                for ((real, delegate), pays_fee) in [
                    (real_b(), signer()),
                    (real_a(), real_b()),
                    (other(), real_a()),
                ]
                .into_iter()
                .zip(consent)
                {
                    add_proxy(&real, &delegate);
                    if pays_fee {
                        enable_real_pays_fee(&real, &delegate);
                    }
                }

                let inner = proxy_call(other(), call_remark());
                for last_level in [
                    inner.clone(),
                    batch_call(vec![inner.clone(), inner.clone()]),
                    batch_all_call(vec![inner.clone(), inner.clone()]),
                    force_batch_call(vec![inner.clone(), inner]),
                ] {
                    let call = proxy_call(real_b(), proxy_call(real_a(), last_level));
                    let (valid_tx, val) =
                        validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
                    assert_eq!(fee_payer(&val), expected, "consent: {consent:?}, {call:?}");
                    assert_eq!(valid_tx.priority, NORMAL_DISPATCH_BASE_PRIORITY);
                }
            });
        }
    }

    #[test]
    fn three_level_batch_keeps_middle_payer_when_items_are_unsupported() {
        new_test_ext().execute_with(|| {
            for (real, delegate) in [
                (real_b(), signer()),
                (real_a(), real_b()),
                (other(), real_a()),
                (signer(), real_a()),
            ] {
                add_proxy(&real, &delegate);
                enable_real_pays_fee(&real, &delegate);
            }

            for calls in [
                vec![],
                vec![proxy_call(other(), call_remark()), call_remark()],
                vec![call_remark(), proxy_call(other(), call_remark())],
                vec![
                    proxy_call(other(), call_remark()),
                    proxy_call(signer(), call_remark()),
                ],
                vec![
                    proxy_call(signer(), call_remark()),
                    proxy_call(other(), call_remark()),
                ],
                vec![
                    proxy_call(other(), call_remark()),
                    proxy_announced_call(real_a(), other(), call_remark()),
                ],
                vec![batch_call(vec![proxy_call(other(), call_remark())])],
            ] {
                for batch in [
                    batch_call(calls.clone()),
                    batch_all_call(calls.clone()),
                    force_batch_call(calls.clone()),
                ] {
                    let call = proxy_call(real_b(), proxy_call(real_a(), batch));
                    let (_, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
                    assert_eq!(fee_payer(&val), real_a(), "{call:?}");
                }
            }
        });
    }

    #[test]
    fn batch_fee_lookup_never_descends_into_items() {
        new_test_ext().execute_with(|| {
            for (real, delegate) in [
                (real_b(), signer()),
                (real_a(), real_b()),
                (other(), real_a()),
            ] {
                add_proxy(&real, &delegate);
                enable_real_pays_fee(&real, &delegate);
            }

            // There is still depth available, but a batch must terminate the lookup.
            let nested = proxy_call(real_a(), proxy_call(other(), call_remark()));
            for calls in [
                vec![nested.clone(), nested.clone()],
                vec![nested.clone(), proxy_call(real_a(), call_remark())],
            ] {
                for batch in [
                    batch_call(calls.clone()),
                    batch_all_call(calls.clone()),
                    force_batch_call(calls.clone()),
                ] {
                    let call = proxy_call(real_b(), batch);
                    let (_, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
                    assert_eq!(fee_payer(&val), real_a(), "{call:?}");
                }
            }
        });
    }

    #[test]
    fn proxy_fee_lookup_stops_at_three_levels() {
        new_test_ext().execute_with(|| {
            for (real, delegate) in [
                (real_b(), signer()),
                (real_a(), real_b()),
                (other(), real_a()),
                (signer(), other()),
            ] {
                add_proxy(&real, &delegate);
                enable_real_pays_fee(&real, &delegate);
            }

            let fourth = proxy_call(signer(), call_remark());
            for inner in [
                fourth.clone(),
                batch_call(vec![fourth.clone()]),
                batch_all_call(vec![fourth.clone()]),
                force_batch_call(vec![fourth]),
            ] {
                let call = proxy_call(real_b(), proxy_call(real_a(), proxy_call(other(), inner)));
                let (_, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
                assert_eq!(fee_payer(&val), other(), "{call:?}");
            }
        });
    }

    #[test]
    fn nested_announced_proxy_does_not_propagate_fees() {
        new_test_ext().execute_with(|| {
            for (real, delegate) in [
                (real_b(), signer()),
                (real_a(), real_b()),
                (other(), real_a()),
            ] {
                add_proxy(&real, &delegate);
                enable_real_pays_fee(&real, &delegate);
            }

            for (call, expected) in [
                (
                    proxy_call(
                        real_b(),
                        proxy_announced_call(
                            real_b(),
                            real_a(),
                            proxy_call(other(), call_remark()),
                        ),
                    ),
                    real_b(),
                ),
                (
                    proxy_call(
                        real_b(),
                        proxy_call(
                            real_a(),
                            proxy_announced_call(real_a(), other(), call_remark()),
                        ),
                    ),
                    real_a(),
                ),
            ] {
                let (_, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
                assert_eq!(fee_payer(&val), expected);
            }
        });
    }

    #[test]
    fn three_level_proxy_respects_revoked_consent() {
        new_test_ext().execute_with(|| {
            for (real, delegate) in [
                (real_b(), signer()),
                (real_a(), real_b()),
                (other(), real_a()),
            ] {
                add_proxy(&real, &delegate);
                enable_real_pays_fee(&real, &delegate);
            }
            let call = proxy_call(
                real_b(),
                proxy_call(real_a(), proxy_call(other(), call_remark())),
            );
            let (_, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), other());

            assert_ok!(Proxy::set_real_pays_fee(
                RuntimeOrigin::signed(other()),
                real_a().into(),
                false,
            ));
            let (_, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_a());

            assert_ok!(Proxy::remove_proxy(
                RuntimeOrigin::signed(real_a()),
                real_b().into(),
                ProxyType::Any,
                0,
            ));
            let (_, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_b());
        });
    }

    #[test]
    fn three_level_proxy_does_not_fall_back_when_payer_cannot_afford_fee() {
        new_test_ext().execute_with(|| {
            for (real, delegate) in [
                (real_b(), signer()),
                (real_a(), real_b()),
                (other(), real_a()),
            ] {
                add_proxy(&real, &delegate);
                enable_real_pays_fee(&real, &delegate);
            }
            assert_ok!(pallet_balances::Pallet::<Runtime>::force_set_balance(
                RuntimeOrigin::root(),
                other().into(),
                crate::ExistentialDeposit::get(),
            ));

            let call = proxy_call(
                real_b(),
                proxy_call(real_a(), proxy_call(other(), call_remark())),
            );
            assert!(matches!(
                validate_call(RuntimeOrigin::signed(signer()), &call),
                Err(TransactionValidityError::Invalid(
                    InvalidTransaction::Payment
                ))
            ));
        });
    }

    #[test]
    fn three_level_proxy_dispatch_charges_deepest_real_without_tip() {
        new_test_ext().execute_with(|| {
            for (real, delegate) in [
                (real_b(), signer()),
                (real_a(), real_b()),
                (other(), real_a()),
            ] {
                add_proxy(&real, &delegate);
                enable_real_pays_fee(&real, &delegate);
            }

            let inner = proxy_call(other(), call_remark());
            for last_level in [
                inner.clone(),
                batch_call(vec![inner.clone(), inner.clone()]),
                batch_all_call(vec![inner.clone(), inner.clone()]),
                force_batch_call(vec![inner.clone(), inner]),
            ] {
                let call = proxy_call(real_b(), proxy_call(real_a(), last_level));
                let info = call.get_dispatch_info();
                let payer_before = pallet_balances::Pallet::<Runtime>::free_balance(other());
                let unchanged = [signer(), real_b(), real_a()].map(|account| {
                    let balance = pallet_balances::Pallet::<Runtime>::free_balance(&account);
                    (account, balance)
                });
                let tip = payer_before.saturating_sub(TaoBalance::new(1_000_000_000));
                let ext = ChargeTransactionPaymentWrapper::<Runtime>::new(tip);
                let post_info = ext
                    .test_run(
                        RuntimeOrigin::signed(signer()),
                        &call,
                        &info,
                        100,
                        0,
                        |origin| {
                            assert_eq!(origin.as_system_origin_signer(), Some(&signer()));
                            call.clone().dispatch(origin)
                        },
                    )
                    .unwrap()
                    .unwrap();

                for real in [real_b(), real_a(), other()] {
                    assert_eq!(
                        pallet_proxy::LastCallResult::<Runtime>::get(real),
                        Some(Ok(()))
                    );
                }
                let fee = pallet_transaction_payment::Pallet::<Runtime>::compute_actual_fee(
                    100,
                    &info,
                    &post_info,
                    TaoBalance::new(0),
                );
                assert!(fee > TaoBalance::new(0));
                assert_eq!(
                    payer_before
                        .saturating_sub(pallet_balances::Pallet::<Runtime>::free_balance(other())),
                    fee,
                );
                for (account, before) in unchanged {
                    assert_eq!(
                        pallet_balances::Pallet::<Runtime>::free_balance(account),
                        before
                    );
                }
            }
        });
    }

    #[test]
    fn three_level_any_proxy_still_requires_consent_at_every_hop() {
        // Nested proxy hops need a type that permits `Proxy::proxy` itself
        // (`Validate` does not). Consent still gates every hop (#3270); filter
        // gating is covered by the sponsored-proxy filter tests below.
        new_test_ext().execute_with(|| {
            for (real, delegate) in [
                (real_b(), signer()),
                (real_a(), real_b()),
                (other(), real_a()),
            ] {
                add_proxy_of(&real, &delegate, ProxyType::Any);
            }
            // Outer opt-in only → outer pays; no deeper consent means no
            // unconsenting real is charged.
            enable_real_pays_fee(&real_b(), &signer());
            let call = proxy_call(
                real_b(),
                proxy_call(real_a(), proxy_call(other(), call_set_weights())),
            );
            let (_, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_b());

            enable_real_pays_fee(&real_a(), &real_b());
            enable_real_pays_fee(&other(), &real_a());
            let (_, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), other());
        });
    }

    #[test]
    fn proxy_fee_weight_covers_consent_proxy_reads_and_batch_margin() {
        new_test_ext().execute_with(|| {
            let call = proxy_call(real_a(), call_remark());
            let declared =
                ChargeTransactionPaymentWrapper::<Runtime>::new(TaoBalance::new(0)).weight(&call);
            let expected_reads = <Runtime as frame_system::Config>::DbWeight::get().reads(7);
            // Hard lower bound: the wrapper adds consent + Proxies + margin reads
            // on top of the inner ChargeTransactionPayment weight.
            assert!(
                declared.proof_size() >= expected_reads.proof_size(),
                "declared={declared:?} expected at least {expected_reads:?}"
            );
        });
    }

    // ============================================================
    // Sponsored proxy must match zero-delay + filter before billing real
    // ============================================================

    #[test]
    fn permitted_zero_delay_proxy_still_charges_real() {
        new_test_ext().execute_with(|| {
            add_proxy_of(&real_a(), &signer(), ProxyType::Weights);
            enable_real_pays_fee(&real_a(), &signer());

            let call = proxy_call(real_a(), call_set_weights());
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_a());
        });
    }

    #[test]
    fn filtered_inner_call_charges_signer_not_real() {
        new_test_ext().execute_with(|| {
            // SmallTransfer permits small transfers / shield carriers, not remark blobs.
            add_proxy_of(&real_a(), &signer(), ProxyType::SmallTransfer);
            enable_real_pays_fee(&real_a(), &signer());

            let call = proxy_call(real_a(), call_remark());
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    #[test]
    fn deposit_guard_wrapped_filtered_call_charges_signer_not_real() {
        new_test_ext().execute_with(|| {
            // Recipient guards allow the `batch_all` wrapper for SmallTransfer, but
            // the guarded remark is still filtered at dispatch — fee must follow.
            add_proxy_of(&real_a(), &signer(), ProxyType::SmallTransfer);
            enable_real_pays_fee(&real_a(), &signer());

            let call = proxy_call(real_a(), deposit_guarded(call_remark()));
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    #[test]
    fn batch_all_with_filtered_child_charges_signer_not_real() {
        new_test_ext().execute_with(|| {
            // `batch_all` itself is recipient-guard allow-listed for SmallTransfer;
            // a non-guard batch whose child fails the filter must not bill real.
            add_proxy_of(&real_a(), &signer(), ProxyType::SmallTransfer);
            enable_real_pays_fee(&real_a(), &signer());

            let call = proxy_call(real_a(), batch_all_call(vec![call_remark()]));
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    #[test]
    fn non_transfer_as_derivative_filtered_child_charges_signer_not_real() {
        new_test_ext().execute_with(|| {
            // NonTransfer admits Utility::as_derivative but not Balances transfers.
            add_proxy_of(&real_a(), &signer(), ProxyType::NonTransfer);
            enable_real_pays_fee(&real_a(), &signer());

            let call = proxy_call(real_a(), as_derivative_call(0, call_transfer()));
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    #[test]
    fn non_transfer_if_else_filtered_child_charges_signer_not_real() {
        new_test_ext().execute_with(|| {
            add_proxy_of(&real_a(), &signer(), ProxyType::NonTransfer);
            enable_real_pays_fee(&real_a(), &signer());

            let call = proxy_call(real_a(), if_else_call(call_remark(), call_transfer()));
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    #[test]
    fn non_transfer_with_weight_filtered_child_charges_signer_not_real() {
        new_test_ext().execute_with(|| {
            add_proxy_of(&real_a(), &signer(), ProxyType::NonTransfer);
            enable_real_pays_fee(&real_a(), &signer());

            let call = proxy_call(real_a(), with_weight_call(call_transfer()));
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    #[test]
    fn deposit_guard_wrapped_permitted_call_still_charges_real() {
        use frame_support::pallet_prelude::BoundedVec;

        new_test_ext().execute_with(|| {
            add_proxy_of(&real_a(), &signer(), ProxyType::SmallTransfer);
            enable_real_pays_fee(&real_a(), &signer());

            let carrier = RuntimeCall::MevShield(pallet_shield::Call::submit_encrypted {
                ciphertext: BoundedVec::truncate_from(vec![0xAA; 256]),
            });
            let call = proxy_call(real_a(), deposit_guarded(carrier));
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_a());
        });
    }

    #[test]
    fn non_zero_delay_proxy_charges_signer_not_real() {
        new_test_ext().execute_with(|| {
            add_proxy_of_with_delay(&real_a(), &signer(), ProxyType::Any, 1);
            enable_real_pays_fee(&real_a(), &signer());

            let call = proxy_call(real_a(), call_remark());
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    #[test]
    fn force_proxy_type_mismatch_charges_signer_not_real() {
        new_test_ext().execute_with(|| {
            add_proxy_of(&real_a(), &signer(), ProxyType::SmallTransfer);
            enable_real_pays_fee(&real_a(), &signer());

            // No matching proxy definition for the forced type → NotProxy at dispatch.
            let call = proxy_call_forced(real_a(), Some(ProxyType::Any), call_remark());
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    #[test]
    fn batch_filtered_inner_calls_do_not_charge_batch_real() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            enable_real_pays_fee(&real_b(), &signer());
            // Inner hop: real_b may proxy for real_a only as Weights — remark is filtered.
            add_proxy_of(&real_a(), &real_b(), ProxyType::Weights);
            enable_real_pays_fee(&real_a(), &real_b());

            let batch = batch_call(vec![
                proxy_call(real_a(), call_remark()),
                proxy_call(real_a(), call_remark()),
            ]);
            let call = proxy_call(real_b(), batch);
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            // Batch sponsorship fails the filter check, so fee stays on the outer real.
            assert_eq!(fee_payer(&val), real_b());
        });
    }

    #[test]
    fn batch_permitted_inner_calls_still_charge_batch_real() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_b(), &signer());
            enable_real_pays_fee(&real_b(), &signer());
            add_proxy_of(&real_a(), &real_b(), ProxyType::Weights);
            enable_real_pays_fee(&real_a(), &real_b());

            let batch = batch_call(vec![
                proxy_call(real_a(), call_set_weights()),
                proxy_call(real_a(), call_commit_weights()),
            ]);
            let call = proxy_call(real_b(), batch);
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), real_a());
        });
    }

    #[test]
    fn narrow_outer_proxy_rejects_batch_and_charges_signer() {
        new_test_ext().execute_with(|| {
            // Weights cannot wrap Utility::batch, so the outer hop fails sponsorship.
            add_proxy_of(&real_b(), &signer(), ProxyType::Weights);
            enable_real_pays_fee(&real_b(), &signer());
            add_proxy(&real_a(), &real_b());
            enable_real_pays_fee(&real_a(), &real_b());

            let batch = batch_call(vec![proxy_call(real_a(), call_set_weights())]);
            let call = proxy_call(real_b(), batch);
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    #[test]
    fn validate_nested_proxy_charges_signer_because_filter_blocks_proxy_call() {
        // Validate cannot nest `Proxy::proxy`, so billing any real for a nested
        // Validate chain would charge for a call that fails with CallFiltered.
        new_test_ext().execute_with(|| {
            for (real, delegate) in [
                (real_b(), signer()),
                (real_a(), real_b()),
                (other(), real_a()),
            ] {
                add_proxy_of(&real, &delegate, ProxyType::Validate);
                enable_real_pays_fee(&real, &delegate);
            }
            let call = proxy_call(
                real_b(),
                proxy_call(real_a(), proxy_call(other(), call_set_weights())),
            );
            let (_, val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }

    // ============================================================
    // Priority override
    // ============================================================

    #[test]
    fn priority_override_normal_dispatch() {
        new_test_ext().execute_with(|| {
            let call = call_remark();
            let (valid_tx, _val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(valid_tx.priority, NORMAL_DISPATCH_BASE_PRIORITY);
        });
    }

    fn operational_info(call: &RuntimeCall) -> DispatchInfo {
        let mut info = call.get_dispatch_info();
        info.class = DispatchClass::Operational;
        info
    }

    #[test]
    fn priority_override_operational_dispatch_from_sudo_key() {
        new_test_ext().execute_with(|| {
            pallet_sudo::Key::<Runtime>::put(signer());
            let call = call_remark();

            let (valid_tx, _val) = validate_call_with_info(
                RuntimeOrigin::signed(signer()),
                &call,
                &operational_info(&call),
            )
            .unwrap();
            assert_eq!(valid_tx.priority, OPERATIONAL_DISPATCH_PRIORITY);
        });
    }

    // Most Operational calls check their origin only at dispatch, so the class alone
    // must not grant the Operational priority.
    #[test]
    fn priority_override_operational_dispatch_from_other_signer() {
        new_test_ext().execute_with(|| {
            pallet_sudo::Key::<Runtime>::put(other());
            let call = call_remark();

            let (valid_tx, _val) = validate_call_with_info(
                RuntimeOrigin::signed(signer()),
                &call,
                &operational_info(&call),
            )
            .unwrap();
            assert_eq!(valid_tx.priority, NORMAL_DISPATCH_BASE_PRIORITY);
        });
    }

    #[test]
    fn priority_override_operational_dispatch_without_sudo_key() {
        new_test_ext().execute_with(|| {
            pallet_sudo::Key::<Runtime>::kill();
            let call = call_remark();

            let (valid_tx, _val) = validate_call_with_info(
                RuntimeOrigin::signed(signer()),
                &call,
                &operational_info(&call),
            )
            .unwrap();
            assert_eq!(valid_tx.priority, NORMAL_DISPATCH_BASE_PRIORITY);
        });
    }

    #[test]
    fn priority_override_normal_dispatch_from_sudo_key() {
        new_test_ext().execute_with(|| {
            pallet_sudo::Key::<Runtime>::put(signer());
            let call = call_remark();

            let (valid_tx, _val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(valid_tx.priority, NORMAL_DISPATCH_BASE_PRIORITY);
        });
    }

    #[test]
    fn priority_override_root_only_call_from_other_signer() {
        new_test_ext().execute_with(|| {
            pallet_sudo::Key::<Runtime>::put(other());
            let call = RuntimeCall::System(SystemCall::set_heap_pages { pages: 64 });
            assert_eq!(call.get_dispatch_info().class, DispatchClass::Operational);

            let (valid_tx, _val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            assert_eq!(valid_tx.priority, NORMAL_DISPATCH_BASE_PRIORITY);
        });
    }

    #[test]
    fn priority_override_mandatory_dispatch() {
        new_test_ext().execute_with(|| {
            let call = call_remark();
            let mut info = call.get_dispatch_info();
            info.class = DispatchClass::Mandatory;

            let (valid_tx, _val) =
                validate_call_with_info(RuntimeOrigin::signed(signer()), &call, &info).unwrap();
            // Mandatory uses the same base as Normal
            assert_eq!(valid_tx.priority, NORMAL_DISPATCH_BASE_PRIORITY);
        });
    }

    #[test]
    fn priority_override_applies_with_real_pays_fee() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_a(), &signer());
            enable_real_pays_fee(&real_a(), &signer());

            let call = proxy_call(real_a(), call_remark());
            let (valid_tx, _val) = validate_call(RuntimeOrigin::signed(signer()), &call).unwrap();
            // Priority override should still apply when real pays fee
            assert_eq!(valid_tx.priority, NORMAL_DISPATCH_BASE_PRIORITY);
        });
    }

    // ============================================================
    // Coldkey pays the fee when a hotkey is the origin
    // ============================================================

    #[test]
    fn hotkey_with_owner_charges_coldkey() {
        new_test_ext().execute_with(|| {
            let hotkey = signer();
            let coldkey = other();

            pallet_subtensor::Owner::<Runtime>::insert(hotkey.clone(), coldkey.clone());

            let call = call_set_weights();
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(hotkey), &call).unwrap();

            assert_eq!(fee_payer(&val), coldkey);
        });
    }

    // Guards against the gate only recognizing `set_weights` rather than the whole group.
    #[test]
    fn other_group_member_charges_coldkey() {
        new_test_ext().execute_with(|| {
            let hotkey = signer();
            let coldkey = other();

            pallet_subtensor::Owner::<Runtime>::insert(hotkey.clone(), coldkey.clone());

            let call = call_commit_weights();
            let (_valid_tx, val) = validate_call(RuntimeOrigin::signed(hotkey), &call).unwrap();

            assert_eq!(fee_payer(&val), coldkey);
        });
    }

    #[test]
    fn hotkey_without_owner_charges_signer() {
        new_test_ext().execute_with(|| {
            let hotkey = signer();

            let call = call_set_weights();
            let (_valid_tx, val) =
                validate_call(RuntimeOrigin::signed(hotkey.clone()), &call).unwrap();

            assert_eq!(fee_payer(&val), hotkey);
        });
    }

    // Full lifecycle (validate → prepare → post_dispatch) via `DispatchTransaction::test_run`,
    // which validate-only tests cannot reach: a `Pays::Yes` allow-listed call debits the coldkey
    // and leaves the hotkey untouched, and a signer-chosen tip is excluded from the debit.
    #[test]
    fn full_lifecycle_debits_coldkey_excluding_tip() {
        new_test_ext().execute_with(|| {
            let hotkey = signer();
            let coldkey = other();

            pallet_subtensor::Owner::<Runtime>::insert(hotkey.clone(), coldkey.clone());

            let call = call_set_weights();
            // Force a fee-bearing call; the real `set_weights` is `Pays::No` in this PR.
            let info = DispatchInfo {
                pays_fee: Pays::Yes,
                ..call.get_dispatch_info()
            };

            let hotkey_before = pallet_balances::Pallet::<Runtime>::free_balance(&hotkey);
            let coldkey_before = pallet_balances::Pallet::<Runtime>::free_balance(&coldkey);

            // Sign with a large tip; it must not reach the coldkey.
            let ext = ChargeTransactionPaymentWrapper::<Runtime>::new(TaoBalance::new(1_000_000));
            assert_ok!(ext.test_run(
                RuntimeOrigin::signed(hotkey.clone()),
                &call,
                &info,
                0,
                0,
                |_origin| Ok(Default::default()),
            ));

            let tipless_fee = pallet_transaction_payment::Pallet::<Runtime>::compute_fee(
                0,
                &info,
                TaoBalance::new(0),
            );
            let coldkey_after = pallet_balances::Pallet::<Runtime>::free_balance(&coldkey);

            assert_eq!(
                pallet_balances::Pallet::<Runtime>::free_balance(&hotkey),
                hotkey_before
            );
            assert!(coldkey_after < coldkey_before, "coldkey should be debited");
            assert_eq!(
                coldkey_before.saturating_sub(coldkey_after),
                tipless_fee,
                "coldkey pays the tipless fee, not the tip"
            );
        });
    }

    // PROTECTED_REGRESSION: governance recovery must stop an ineligible delegate from charging the recovered account; changes require explicit human approval.
    #[test]
    fn recovered_account_stops_paying_an_ineligible_delegates_fees() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_a(), &signer());
            enable_real_pays_fee(&real_a(), &signer());
            let key = pallet_pq_keys::ml_dsa_65_public_from_seed(&[3; 32]);
            assert_ok!(crate::PqKeys::governance_recover(
                RuntimeOrigin::root(),
                pallet_pq_keys::RecoveryTarget::Native(real_a()),
                pallet_pq_keys::PqScheme::MlDsa65,
                frame_support::BoundedVec::truncate_from(key.to_vec())
            ));
            let call = proxy_call(real_a(), call_remark());
            let info = call.get_dispatch_info();
            let real_before = crate::Balances::free_balance(real_a());
            let signer_before = crate::Balances::free_balance(signer());
            let ext = ChargeTransactionPaymentWrapper::<Runtime>::new(TaoBalance::new(0));
            assert_ok!(ext.test_run(
                RuntimeOrigin::signed(signer()),
                &call,
                &info,
                0,
                0,
                |_origin| Ok(Default::default())
            ));
            assert_eq!(crate::Balances::free_balance(real_a()), real_before);
            assert!(crate::Balances::free_balance(signer()) < signer_before);
        });
    }

    // Full lifecycle for the proxy opt-in path: the real pays the protocol fee for its
    // delegate, and the delegate's tip is never billed to the real. The tip is a free field
    // in the signed extrinsic, so without this bound a delegate could spend the real's whole
    // balance through the fee extension no matter how narrow its proxy type is.
    #[test]
    fn full_lifecycle_real_pays_fee_excluding_tip() {
        new_test_ext().execute_with(|| {
            add_proxy(&real_a(), &signer());
            enable_real_pays_fee(&real_a(), &signer());

            let call = proxy_call(real_a(), call_remark());
            let info = DispatchInfo {
                pays_fee: Pays::Yes,
                ..call.get_dispatch_info()
            };

            let real_before = pallet_balances::Pallet::<Runtime>::free_balance(real_a());
            let signer_before = pallet_balances::Pallet::<Runtime>::free_balance(signer());

            // A tip almost as large as the real's whole balance.
            let tip = real_before.saturating_sub(TaoBalance::new(1_000_000_000));
            let ext = ChargeTransactionPaymentWrapper::<Runtime>::new(tip);
            assert_ok!(ext.test_run(
                RuntimeOrigin::signed(signer()),
                &call,
                &info,
                0,
                0,
                |_origin| Ok(Default::default()),
            ));

            let tipless_fee = pallet_transaction_payment::Pallet::<Runtime>::compute_fee(
                0,
                &info,
                TaoBalance::new(0),
            );
            let real_after = pallet_balances::Pallet::<Runtime>::free_balance(real_a());

            assert_eq!(
                real_before.saturating_sub(real_after),
                tipless_fee,
                "the real pays the tipless fee only"
            );
            assert_eq!(
                pallet_balances::Pallet::<Runtime>::free_balance(signer()),
                signer_before,
                "the delegate is not charged when the real opted in"
            );
        });
    }

    // Owner is set, yet a call outside the group is never redirected: the signer pays.
    #[test]
    fn ineligible_call_charges_signer() {
        new_test_ext().execute_with(|| {
            let hotkey = signer();
            let coldkey = other();

            pallet_subtensor::Owner::<Runtime>::insert(hotkey.clone(), coldkey);

            let call = call_remark();
            let (_valid_tx, val) =
                validate_call(RuntimeOrigin::signed(hotkey.clone()), &call).unwrap();

            assert_eq!(fee_payer(&val), hotkey);
        });
    }

    #[test]
    fn ec_freeze_rejects_classical_p384_and_unregistered_v1_tips_while_allowing_pq_and_tipless() {
        new_test_ext().execute_with(|| {
            pallet_pq_keys::EcFrozen::<Runtime>::put(true);
            let call = call_remark();
            let info = DispatchInfo {
                pays_fee: Pays::Yes,
                ..call.get_dispatch_info()
            };
            let signer_before = pallet_balances::Pallet::<Runtime>::free_balance(signer());

            // Non-zero tip on an ordinary classical call is rejected during validate and prepare.
            let huge_tip = signer_before.saturating_sub(TaoBalance::new(1_000_000_000));
            let tipped_ext = ChargeTransactionPaymentWrapper::<Runtime>::new(huge_tip);
            assert_eq!(
                tipped_ext
                    .validate(
                        RuntimeOrigin::signed(signer()),
                        &call,
                        &info,
                        100,
                        (),
                        &TxBaseImplication(()),
                        TransactionSource::External,
                    )
                    .err(),
                Some(TransactionValidityError::Invalid(
                    InvalidTransaction::Payment
                ))
            );
            assert_eq!(
                tipped_ext
                    .clone()
                    .prepare(
                        Val::Charge {
                            tip: huge_tip,
                            who: signer(),
                            fee_with_tip: huge_tip.saturating_add(TaoBalance::new(1_000)),
                        },
                        &RuntimeOrigin::signed(signer()),
                        &call,
                        &info,
                        100,
                    )
                    .err(),
                Some(TransactionValidityError::Invalid(
                    InvalidTransaction::Payment
                ))
            );

            // P-384 rolling signatures are still EC-based and must also reject tips under freeze.
            pallet_pq_keys::with_pq_authorization(
                pallet_pq_keys::PqAuthorization::P384Rolling,
                || {
                    assert_eq!(
                        tipped_ext
                            .validate(
                                RuntimeOrigin::signed(signer()),
                                &call,
                                &info,
                                100,
                                (),
                                &TxBaseImplication(()),
                                TransactionSource::External,
                            )
                            .err(),
                        Some(TransactionValidityError::Invalid(
                            InvalidTransaction::Payment
                        ))
                    );
                },
            );

            // AUTHORIZED = true without PQ authorization (unregistered V1) must still reject tips.
            let auth_tipped_ext = ChargeTransactionPaymentWrapper::<Runtime>::new(huge_tip)
                .with_account_authorization();
            assert_eq!(
                auth_tipped_ext
                    .validate(
                        RuntimeOrigin::signed(signer()),
                        &call,
                        &info,
                        100,
                        (),
                        &TxBaseImplication(()),
                        TransactionSource::External,
                    )
                    .err(),
                Some(TransactionValidityError::Invalid(
                    InvalidTransaction::Payment
                ))
            );
            assert_eq!(
                pallet_balances::Pallet::<Runtime>::free_balance(signer()),
                signer_before,
                "rejected tips must not deduct balance"
            );

            // Tipless classical call remains valid under EC freeze.
            let tipless_ext = ChargeTransactionPaymentWrapper::<Runtime>::new(TaoBalance::new(0));
            assert_ok!(tipless_ext.validate(
                RuntimeOrigin::signed(signer()),
                &call,
                &info,
                100,
                (),
                &TxBaseImplication(()),
                TransactionSource::External,
            ));

            // True PQ/Hashed/Rotating authorizations keep tips enabled.
            for auth in [
                pallet_pq_keys::PqAuthorization::PqKeys,
                pallet_pq_keys::PqAuthorization::HashedPq,
                pallet_pq_keys::PqAuthorization::HashedRotating,
            ] {
                pallet_pq_keys::with_pq_authorization(auth, || {
                    assert_ok!(tipped_ext.validate(
                        RuntimeOrigin::signed(signer()),
                        &call,
                        &info,
                        100,
                        (),
                        &TxBaseImplication(()),
                        TransactionSource::External,
                    ));
                    assert_ok!(auth_tipped_ext.validate(
                        RuntimeOrigin::signed(signer()),
                        &call,
                        &info,
                        100,
                        (),
                        &TxBaseImplication(()),
                        TransactionSource::External,
                    ));
                });
            }

            // Sponsored calls still drop tips to zero instead of rejecting or charging the tip.
            add_proxy(&real_a(), &signer());
            enable_real_pays_fee(&real_a(), &signer());
            let proxy_remark = proxy_call(real_a(), call_remark());
            let proxy_info = DispatchInfo {
                pays_fee: Pays::Yes,
                ..proxy_remark.get_dispatch_info()
            };
            let (_valid_tx, val, _) = tipped_ext
                .validate(
                    RuntimeOrigin::signed(signer()),
                    &proxy_remark,
                    &proxy_info,
                    100,
                    (),
                    &TxBaseImplication(()),
                    TransactionSource::External,
                )
                .unwrap();
            assert!(matches!(val, Val::Charge { tip, .. } if tip == TaoBalance::new(0)));
        });
    }

    #[test]
    fn close_gamma_deposit_refunds_direct_success_and_charges_failures_and_wrappers() {
        new_test_ext().execute_with(|| {
            use subtensor_runtime_common::{GammaBalance, NetUid, Token};

            let netuid = NetUid::from(1);
            pallet_subtensor::NetworksAdded::<Runtime>::insert(netuid, true);
            let (coldkey, delegate) = (real_a(), signer());
            let (empty_hk, full_hk, batch_hk, proxy_hk) = (
                AccountId::from([41u8; 32]),
                AccountId::from([42u8; 32]),
                AccountId::from([43u8; 32]),
                AccountId::from([44u8; 32]),
            );
            for (hk, balance) in [
                (&empty_hk, GammaBalance::ZERO),
                (&full_hk, GammaBalance::new(1_000_000_000)),
                (&batch_hk, GammaBalance::ZERO),
                (&proxy_hk, GammaBalance::ZERO),
            ] {
                pallet_subtensor::GammaDeposits::<Runtime>::insert(
                    netuid,
                    hk,
                    pallet_subtensor::GammaDeposit {
                        coldkey: coldkey.clone(),
                        balance,
                        daily_spend_cap: None,
                    },
                );
                pallet_subtensor::ColdkeyGammaHotkeys::<Runtime>::mutate(
                    netuid,
                    &coldkey,
                    |hotkeys| hotkeys.try_push(hk.clone()).unwrap(),
                );
            }
            add_proxy(&coldkey, &delegate);

            let close = |hotkey: &AccountId| {
                RuntimeCall::SubtensorModule(pallet_subtensor::Call::close_gamma_deposit {
                    hotkey: hotkey.clone(),
                    netuid,
                })
            };
            let run = |who: &AccountId, call: RuntimeCall| {
                let before = pallet_balances::Pallet::<Runtime>::free_balance(who);
                let info = call.get_dispatch_info();
                let ext = ChargeTransactionPaymentWrapper::<Runtime>::new(TaoBalance::ZERO);
                let res = ext
                    .test_run(
                        RuntimeOrigin::signed(who.clone()),
                        &call,
                        &info,
                        100,
                        0,
                        |o| call.clone().dispatch(o),
                    )
                    .unwrap();
                let after = pallet_balances::Pallet::<Runtime>::free_balance(who);
                (res, before, after)
            };

            let (res, before, after) = run(&coldkey, close(&empty_hk));
            assert_ok!(res);
            assert_eq!(after, before);
            assert_eq!(
                pallet_subtensor::GammaDeposits::<Runtime>::get(netuid, &empty_hk),
                None
            );

            let (res, before, after) = run(&coldkey, close(&full_hk));
            assert_eq!(
                res.unwrap_err().error,
                pallet_subtensor::Error::<Runtime>::GammaDepositNotEmpty.into()
            );
            assert!(after < before);
            assert!(pallet_subtensor::GammaDeposits::<Runtime>::contains_key(
                netuid, &full_hk
            ));

            let (res, before, after) = run(&coldkey, batch_call(vec![close(&batch_hk)]));
            assert_ok!(res);
            assert!(after < before);
            assert_eq!(
                pallet_subtensor::GammaDeposits::<Runtime>::get(netuid, &batch_hk),
                None
            );

            let (res, before, after) =
                run(&delegate, proxy_call(coldkey.clone(), close(&proxy_hk)));
            assert_ok!(res);
            assert!(after < before);
            assert_eq!(
                pallet_subtensor::GammaDeposits::<Runtime>::get(netuid, &proxy_hk),
                None
            );
            assert_eq!(
                pallet_subtensor::ColdkeyGammaHotkeys::<Runtime>::get(netuid, &coldkey)
                    .into_inner(),
                vec![full_hk]
            );
        });
    }

    #[test]
    fn restricted_proxy_rejects_create_pure_and_utility_wrappers() {
        new_test_ext().execute_with(|| {
            // NonTransfer admits Proxy and Utility through InfraCommonCalls, isolating the
            // per-variant guards rather than ProxyType::Staking's coarse pallet filter.
            add_proxy_of(&real_a(), &signer(), ProxyType::NonTransfer);
            enable_real_pays_fee(&real_a(), &signer());

            let create_pure = RuntimeCall::Proxy(pallet_proxy::Call::create_pure {
                proxy_type: ProxyType::Any,
                delay: 0,
                index: 0,
            });
            let create_safe_pure = RuntimeCall::Proxy(pallet_proxy::Call::create_safe_pure {
                proxy_type: ProxyType::Any,
                delay: 0,
                index: 0,
            });
            let dispatch_as = RuntimeCall::Utility(pallet_utility::Call::dispatch_as {
                as_origin: Box::new(crate::OriginCaller::system(
                    frame_system::RawOrigin::Signed(real_a()),
                )),
                call: Box::new(call_remark()),
            });
            let safe_deriv_disallowed =
                RuntimeCall::Utility(pallet_utility::Call::as_safe_derivative {
                    index: 0,
                    call: Box::new(call_transfer()),
                });

            for inner in [
                create_pure.clone(),
                create_safe_pure.clone(),
                with_weight_call(call_remark()),
                dispatch_as,
                safe_deriv_disallowed,
            ] {
                let outer = proxy_call(real_a(), inner);
                let (_, val) = validate_call(RuntimeOrigin::signed(signer()), &outer).unwrap();
                assert_eq!(fee_payer(&val), signer());
            }
            assert!(!frame_support::traits::InstanceFilter::filter(
                &ProxyType::NonTransfer,
                &create_pure
            ));

            // Dispatch-level Proxy::do_proxy also blocks create_pure/create_safe_pure on non-Any.
            frame_system::Pallet::<Runtime>::set_block_number(1);
            for call in [create_pure, create_safe_pure] {
                frame_system::Pallet::<Runtime>::reset_events();
                assert_ok!(pallet_proxy::Pallet::<Runtime>::proxy(
                    RuntimeOrigin::signed(signer()),
                    sp_runtime::MultiAddress::Id(real_a()),
                    None,
                    Box::new(call),
                ));
                frame_system::Pallet::<Runtime>::assert_last_event(
                    pallet_proxy::Event::<Runtime>::ProxyExecuted {
                        result: Err(frame_system::Error::<Runtime>::CallFiltered.into()),
                    }
                    .into(),
                );
            }
        });
    }

    // PROTECTED_REGRESSION: deposit-guarded Pays::No calls and nested proxy wrappers must never
    // sponsor fees onto coldkeys or outer real accounts; changes require explicit human approval.
    #[test]
    fn deposit_guarded_pays_no_call_and_nested_proxy_do_not_sponsor_fees() {
        new_test_ext().execute_with(|| {
            pallet_subtensor::Owner::<Runtime>::insert(signer(), real_a());

            let guarded_pays_no = deposit_guarded(RuntimeCall::SubtensorModule(
                pallet_subtensor::Call::batch_set_weights {
                    netuids: vec![],
                    weights: vec![],
                    version_keys: vec![],
                },
            ));
            let (_, val) =
                validate_call(RuntimeOrigin::signed(signer()), &guarded_pays_no).unwrap();
            assert_eq!(fee_payer(&val), signer());

            // Nested Proxy::proxy(..., Utility::with_weight) must not be sponsored by real_a.
            add_proxy_of(&real_a(), &signer(), ProxyType::Any);
            enable_real_pays_fee(&real_a(), &signer());
            add_proxy_of(&real_b(), &real_a(), ProxyType::Any);
            enable_real_pays_fee(&real_b(), &real_a());
            let nested_with_weight = proxy_call(
                real_a(),
                proxy_call(real_b(), with_weight_call(call_remark())),
            );
            let (_, val) =
                validate_call(RuntimeOrigin::signed(signer()), &nested_with_weight).unwrap();
            assert_eq!(fee_payer(&val), signer());

            // Outer restricted NonTransfer must still filter transfer inside inner Any proxy.
            assert_ok!(pallet_proxy::Pallet::<Runtime>::remove_proxies(
                RuntimeOrigin::signed(real_a())
            ));
            add_proxy_of(&real_a(), &signer(), ProxyType::NonTransfer);
            enable_real_pays_fee(&real_a(), &signer());
            let nested_filtered = proxy_call(real_a(), proxy_call(real_b(), call_transfer()));
            let (_, val) =
                validate_call(RuntimeOrigin::signed(signer()), &nested_filtered).unwrap();
            assert_eq!(fee_payer(&val), signer());
        });
    }
}
