//! Standard v4 signatures authenticate the rotating key; this wire-transparent
//! adapter applies nonce, fee and call policy to its permanent account.
use crate::{AccountId, Runtime, RuntimeCall, RuntimeOrigin, TxExtension};
use alloc::{boxed::Box, vec::Vec};
use codec::{Decode, DecodeWithMemTracking, Encode};
use frame_support::{
    dispatch::{DispatchResult, PostDispatchInfo},
    ensure,
    weights::Weight,
};
use pallet_hashed_accounts::{SudoOverrideMode, weights::WeightInfo};
use scale_info::TypeInfo;
use sp_runtime::{
    DispatchError,
    traits::{
        DispatchInfoOf, Implication, StaticLookup, TransactionExtension,
        TransactionExtensionMetadata, ValidateResult,
    },
    transaction_validity::{
        InvalidTransaction, TransactionSource, TransactionValidity, TransactionValidityError,
    },
};

#[cfg(test)]
frame_support::parameter_types! { pub static TestVerificationWeight: Weight = Weight::MAX; }
#[cfg(test)]
pub struct TestWeights;
#[cfg(test)]
impl WeightInfo for TestWeights {
    fn register_falcon() -> Weight {
        TestVerificationWeight::get()
    }
    fn check_registered_falcon() -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_fixed_falcon512(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_fixed_falcon512_invalid(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_fixed_falcon1024(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_fixed_falcon1024_invalid(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_falcon512(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_falcon512_invalid(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_falcon1024(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_falcon1024_invalid(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn register_mldsa65() -> Weight {
        TestVerificationWeight::get()
    }
    fn check_registered_mldsa65() -> Weight {
        TestVerificationWeight::get()
    }
    fn register_derived() -> Weight {
        TestVerificationWeight::get()
    }
    fn register_derived_sponsored() -> Weight {
        TestVerificationWeight::get()
    }
    fn check_derived() -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_mldsa65(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_mldsa65_invalid(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_fixed_mldsa65(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_fixed_mldsa65_invalid(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize_ed25519(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
    fn check_registered() -> Weight {
        TestVerificationWeight::get()
    }
    fn register() -> Weight {
        TestVerificationWeight::get()
    }
    fn authorize(_: u32) -> Weight {
        TestVerificationWeight::get()
    }
}

const MAX_SUDO_WRAPPER_DEPTH: usize = 8;

/// Thread/dispatch-scoped stateless fixed PQ signer, active during `CheckedExtrinsic::apply`
/// so runtime policies can recognize stateless `FixedMlDsa65` / `FixedFalcon512` /
/// `FixedFalcon1024` accounts opting into protected derived accounts without mutating
/// `authentication_kind` for unregistered stateless calls.
#[derive(Clone, PartialEq, Eq)]
struct StatelessPqSigner(AccountId);

struct StatelessPqSignerGuard(Option<StatelessPqSigner>);
impl Drop for StatelessPqSignerGuard {
    fn drop(&mut self) {
        frame_support::dispatch_context::with_context::<StatelessPqSigner, _>(|value| {
            if let Some(previous) = self.0.take() {
                value.set(previous);
            } else {
                value.clear();
            }
        });
    }
}

pub(crate) fn with_stateless_pq_signer<R>(
    signer: Option<AccountId>,
    apply: impl FnOnce() -> R,
) -> R {
    let Some(signer) = signer else {
        return apply();
    };
    use frame_support::dispatch_context::{run_in_context, with_context};
    run_in_context(|| {
        let previous = with_context::<StatelessPqSigner, _>(|value| {
            let previous = value.get().cloned();
            value.set(StatelessPqSigner(signer));
            previous
        })
        .flatten();
        let _guard = StatelessPqSignerGuard(previous);
        apply()
    })
}

pub(crate) fn is_current_stateless_pq_signer(account: &AccountId) -> bool {
    frame_support::dispatch_context::with_context::<StatelessPqSigner, _>(|value| {
        value.get().is_some_and(|s| &s.0 == account)
    })
    .unwrap_or(false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PqOuterSignerKind {
    None,
    StatelessFixed,
    RotatingPq,
}

impl PqOuterSignerKind {
    pub(crate) const fn can_act_as_pq_parent(self) -> bool {
        matches!(self, Self::StatelessFixed | Self::RotatingPq)
    }

    pub(crate) const fn requires_protected_derivative_at_dispatch(self) -> bool {
        matches!(self, Self::RotatingPq)
    }
}

#[derive(Clone, PartialEq, Eq)]
struct PqOuterSigner(AccountId, PqOuterSignerKind);

struct PqOuterSignerGuard(Option<PqOuterSigner>);
impl Drop for PqOuterSignerGuard {
    fn drop(&mut self) {
        frame_support::dispatch_context::with_context::<PqOuterSigner, _>(|value| {
            if let Some(previous) = self.0.take() {
                value.set(previous);
            } else {
                value.clear();
            }
        });
    }
}

pub(crate) fn with_pq_outer_signer<R>(
    signer: Option<(AccountId, PqOuterSignerKind)>,
    apply: impl FnOnce() -> R,
) -> R {
    let Some((signer, kind)) = signer else {
        return apply();
    };
    if kind == PqOuterSignerKind::None {
        return apply();
    }
    use frame_support::dispatch_context::{run_in_context, with_context};
    run_in_context(|| {
        let previous = with_context::<PqOuterSigner, _>(|value| {
            let previous = value.get().cloned();
            value.set(PqOuterSigner(signer, kind));
            previous
        })
        .flatten();
        let _guard = PqOuterSignerGuard(previous);
        apply()
    })
}

pub(crate) fn current_pq_outer_signer_kind(account: &AccountId) -> PqOuterSignerKind {
    let kind = frame_support::dispatch_context::with_context::<PqOuterSigner, _>(|value| {
        value.get().filter(|s| &s.0 == account).map(|s| s.1)
    })
    .flatten()
    .unwrap_or(PqOuterSignerKind::None);
    if kind != PqOuterSignerKind::None {
        kind
    } else if is_current_stateless_pq_signer(account) {
        PqOuterSignerKind::StatelessFixed
    } else {
        PqOuterSignerKind::None
    }
}

pub(crate) fn is_current_pq_outer_signer(account: &AccountId) -> bool {
    current_pq_outer_signer_kind(account).can_act_as_pq_parent()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FullSudoOverride(bool);

struct FullSudoOverrideGuard(Option<FullSudoOverride>);
impl Drop for FullSudoOverrideGuard {
    fn drop(&mut self) {
        frame_support::dispatch_context::with_context::<FullSudoOverride, _>(|value| {
            if let Some(previous) = self.0.take() {
                value.set(previous);
            } else {
                value.clear();
            }
        });
    }
}

pub(crate) fn with_full_sudo_override<R>(active: bool, apply: impl FnOnce() -> R) -> R {
    if !active {
        return apply();
    }
    use frame_support::dispatch_context::{run_in_context, with_context};
    run_in_context(|| {
        let previous = with_context::<FullSudoOverride, _>(|value| {
            let previous = value.get().copied();
            value.set(FullSudoOverride(true));
            previous
        })
        .flatten();
        let _guard = FullSudoOverrideGuard(previous);
        apply()
    })
}

pub(crate) fn is_current_full_sudo_override() -> bool {
    frame_support::dispatch_context::with_context::<FullSudoOverride, _>(|value| {
        value.get().is_some_and(|s| s.0)
    })
    .unwrap_or(false)
}

fn combine_sudo_modes(a: SudoOverrideMode, b: SudoOverrideMode) -> SudoOverrideMode {
    match (a, b) {
        (SudoOverrideMode::None, _) | (_, SudoOverrideMode::None) => SudoOverrideMode::None,
        (SudoOverrideMode::Full, SudoOverrideMode::Full) => SudoOverrideMode::Full,
        _ => SudoOverrideMode::DisabledPauseOnly,
    }
}

fn is_direct_any_sudo_delegate(origin: &AccountId, sudo_key: &AccountId) -> bool {
    compatible_authority(sudo_key, origin)
        && crate::pallet_proxy::Proxies::<Runtime>::get(sudo_key)
            .0
            .into_iter()
            .any(|p| p.delegate == *origin && p.proxy_type == crate::ProxyType::Any && p.delay == 0)
}

/// True ONLY when `account` is executing a `Sudo` call right now (or submitting a
/// `MevShield::submit_encrypted` carrier as the active `Sudo::Key` or its zero-delay `Any` proxy
/// delegate): direct `Sudo`, valid zero-delay/matured `Proxy`, `Utility` derivative/batch/wrapper,
/// `as_multi_threshold_1*`, or final threshold-meeting `as_multi*`.
pub(crate) fn is_active_sudo_call(account: &AccountId, call: &RuntimeCall) -> bool {
    let pq_outer_kind = current_pq_outer_signer_kind(account);
    classify_sudo_call_with_signer_kind(account, call, pq_outer_kind).is_full()
}

pub(crate) fn classify_sudo_call_with_signer_kind(
    account: &AccountId,
    call: &RuntimeCall,
    pq_outer_kind: PqOuterSignerKind,
) -> SudoOverrideMode {
    if !matches!(
        call,
        RuntimeCall::Sudo(_)
            | RuntimeCall::Proxy(_)
            | RuntimeCall::Multisig(_)
            | RuntimeCall::Utility(_)
            | RuntimeCall::MevShield(_)
    ) {
        return SudoOverrideMode::None;
    }
    let Some(sudo_key) = pallet_sudo::Key::<Runtime>::get() else {
        return SudoOverrideMode::None;
    };
    classify_sudo_call_inner(account, call, &sudo_key, &[], 0, pq_outer_kind, account)
}

fn classify_sudo_call_inner(
    origin: &AccountId,
    call: &RuntimeCall,
    sudo_key: &AccountId,
    proxy_filters: &[crate::ProxyType],
    depth: usize,
    pq_outer_kind: PqOuterSignerKind,
    outer_signer: &AccountId,
) -> SudoOverrideMode {
    use frame_support::traits::{InstanceFilter, ReservableCurrency};
    use sp_runtime::traits::Hash;

    if depth >= MAX_SUDO_WRAPPER_DEPTH {
        return SudoOverrideMode::None;
    }
    if !proxy_filters
        .iter()
        .all(|proxy_type| proxy_type.filter(call))
    {
        return SudoOverrideMode::None;
    }

    match call {
        RuntimeCall::Sudo(_) => {
            if *origin == *sudo_key {
                SudoOverrideMode::Full
            } else {
                SudoOverrideMode::None
            }
        }
        RuntimeCall::MevShield(pallet_shield::Call::submit_encrypted { .. }) => {
            if depth == 0
                && proxy_filters.is_empty()
                && (*origin == *sudo_key || is_direct_any_sudo_delegate(origin, sudo_key))
            {
                SudoOverrideMode::Full
            } else {
                SudoOverrideMode::None
            }
        }
        RuntimeCall::Proxy(crate::pallet_proxy::Call::proxy {
            real,
            force_proxy_type,
            call: inner,
        }) => {
            let crate::Address::Id(real_id) = real else {
                return SudoOverrideMode::None;
            };
            if !compatible_authority(real_id, origin) {
                return SudoOverrideMode::None;
            }
            let Some(def) = crate::pallet_proxy::Proxies::<Runtime>::get(real_id)
                .0
                .into_iter()
                .find(|p| {
                    p.delegate == *origin && force_proxy_type.is_none_or(|f| f == p.proxy_type)
                })
            else {
                return SudoOverrideMode::None;
            };
            if def.delay != 0 {
                return SudoOverrideMode::None;
            }
            let mut next_filters = proxy_filters.to_vec();
            next_filters.push(def.proxy_type);
            classify_sudo_call_inner(
                real_id,
                inner,
                sudo_key,
                &next_filters,
                depth.saturating_add(1),
                pq_outer_kind,
                outer_signer,
            )
        }
        RuntimeCall::Proxy(crate::pallet_proxy::Call::proxy_announced {
            delegate,
            real,
            force_proxy_type,
            call: inner,
        }) => {
            let (crate::Address::Id(delegate_id), crate::Address::Id(real_id)) = (delegate, real)
            else {
                return SudoOverrideMode::None;
            };
            if delegate_id != origin {
                return SudoOverrideMode::None;
            }
            if !compatible_authority(real_id, delegate_id)
                || !<HashedProxyPolicy as crate::pallet_proxy::ProxyAccountPolicy<AccountId>>::allows_announced_execution(real_id, delegate_id)
            {
                return SudoOverrideMode::None;
            }
            let Some(def) = crate::pallet_proxy::Proxies::<Runtime>::get(real_id)
                .0
                .into_iter()
                .find(|p| {
                    p.delegate == *delegate_id && force_proxy_type.is_none_or(|f| f == p.proxy_type)
                })
            else {
                return SudoOverrideMode::None;
            };
            let call_hash = <Runtime as crate::pallet_proxy::Config>::CallHasher::hash_of(inner);
            let now = crate::System::block_number();
            let valid_from = crate::pallet_proxy::AnnouncementValidFrom::<Runtime>::get();
            let has_mature_announcement =
                crate::pallet_proxy::Announcements::<Runtime>::get(delegate_id)
                    .0
                    .into_iter()
                    .any(|ann| {
                        valid_from.is_none_or(|boundary| *ann.height() >= boundary)
                            && *ann.real() == *real_id
                            && *ann.call_hash() == call_hash
                            && now.saturating_sub(*ann.height()) >= def.delay
                    });
            if !has_mature_announcement {
                return SudoOverrideMode::None;
            }
            let mut next_filters = proxy_filters.to_vec();
            next_filters.push(def.proxy_type);
            classify_sudo_call_inner(
                real_id,
                inner,
                sudo_key,
                &next_filters,
                depth.saturating_add(1),
                pq_outer_kind,
                outer_signer,
            )
        }
        RuntimeCall::Utility(utility_call) => match utility_call {
            crate::pallet_utility::Call::batch { calls }
            | crate::pallet_utility::Call::batch_all { calls }
            | crate::pallet_utility::Call::force_batch { calls } => {
                if calls.is_empty() {
                    return SudoOverrideMode::None;
                }
                let mut acc = SudoOverrideMode::Full;
                for inner in calls {
                    let mode = classify_sudo_call_inner(
                        origin,
                        inner,
                        sudo_key,
                        proxy_filters,
                        depth.saturating_add(1),
                        pq_outer_kind,
                        outer_signer,
                    );
                    acc = combine_sudo_modes(acc, mode);
                    if acc == SudoOverrideMode::None {
                        return SudoOverrideMode::None;
                    }
                }
                acc
            }
            crate::pallet_utility::Call::if_else { main, fallback } => {
                let m = classify_sudo_call_inner(
                    origin,
                    main,
                    sudo_key,
                    proxy_filters,
                    depth.saturating_add(1),
                    pq_outer_kind,
                    outer_signer,
                );
                let f = classify_sudo_call_inner(
                    origin,
                    fallback,
                    sudo_key,
                    proxy_filters,
                    depth.saturating_add(1),
                    pq_outer_kind,
                    outer_signer,
                );
                combine_sudo_modes(m, f)
            }
            crate::pallet_utility::Call::as_derivative { index, call: inner } => {
                if (pq_outer_kind.requires_protected_derivative_at_dispatch()
                    && origin == outer_signer)
                    || <HashedDerivedPolicy as crate::pallet_utility::DerivedAccountPolicy<
                        AccountId,
                    >>::requires_protection(origin)
                {
                    return SudoOverrideMode::None;
                }
                let Ok(child) = crate::Utility::derivative_account_id(origin.clone(), *index)
                else {
                    return SudoOverrideMode::None;
                };
                if !<HashedDerivedPolicy as crate::pallet_utility::DerivedAccountPolicy<
                    AccountId,
                >>::allows_derived_dispatch(&child)
                {
                    return SudoOverrideMode::None;
                }
                classify_sudo_call_inner(
                    &child,
                    inner,
                    sudo_key,
                    proxy_filters,
                    depth.saturating_add(1),
                    pq_outer_kind,
                    outer_signer,
                )
            }
            crate::pallet_utility::Call::as_protected_derivative { index, call: inner } => {
                let allowed_parent = (pq_outer_kind.can_act_as_pq_parent()
                    && origin == outer_signer)
                    || <HashedDerivedPolicy as crate::pallet_utility::DerivedAccountPolicy<
                        AccountId,
                    >>::can_create_protected(origin);
                if !allowed_parent {
                    return SudoOverrideMode::None;
                }
                let Ok(child) = crate::Utility::derivative_account_id(origin.clone(), *index)
                else {
                    return SudoOverrideMode::None;
                };
                if !<HashedDerivedPolicy as crate::pallet_utility::DerivedAccountPolicy<
                    AccountId,
                >>::allows_derived_dispatch(&child)
                {
                    return SudoOverrideMode::None;
                }
                let expected_descriptor = pallet_hashed_accounts::DerivedDescriptor::Derivative {
                    parent: origin.clone(),
                    index: *index,
                };
                let existing = pallet_hashed_accounts::DerivedAuthorities::<Runtime>::get(&child);
                if let Some(record) = &existing
                    && record.descriptor != expected_descriptor
                {
                    return SudoOverrideMode::None;
                }
                let inner_mode = classify_sudo_call_inner(
                    &child,
                    inner,
                    sudo_key,
                    proxy_filters,
                    depth.saturating_add(1),
                    pq_outer_kind,
                    outer_signer,
                );
                if existing.is_none()
                    && !inner_mode.is_full()
                    && !(<Runtime as pallet_hashed_accounts::Config>::Enabled::get()
                        && crate::Balances::can_reserve(
                            origin,
                            pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::get(),
                        ))
                {
                    return SudoOverrideMode::None;
                }
                inner_mode
            }
            crate::pallet_utility::Call::as_safe_derivative { index, call: inner } => {
                let Ok(child) = crate::Utility::safe_derivative_account_id(origin.clone(), *index)
                else {
                    return SudoOverrideMode::None;
                };
                if !<HashedDerivedPolicy as crate::pallet_utility::DerivedAccountPolicy<
                    AccountId,
                >>::allows_derived_dispatch(&child)
                {
                    return SudoOverrideMode::None;
                }
                classify_sudo_call_inner(
                    &child,
                    inner,
                    sudo_key,
                    proxy_filters,
                    depth.saturating_add(1),
                    pq_outer_kind,
                    outer_signer,
                )
            }
            _ => SudoOverrideMode::None,
        },
        RuntimeCall::Multisig(ms_call) => {
            let max_sigs = crate::MaxSignatories::get() as usize;
            let resolve_multisig = |other: &[AccountId],
                                    threshold: u16,
                                    safe: bool|
             -> Option<AccountId> {
                if other.is_empty()
                    || other.len() >= max_sigs
                    || threshold == 0
                    || !other.windows(2).all(|w| matches!(w, [a, b] if a < b))
                    || other.binary_search(origin).is_ok()
                {
                    return None;
                }
                let mut members = Vec::with_capacity(other.len().saturating_add(1));
                members.extend_from_slice(other);
                members.push(origin.clone());
                members.sort();
                let ms_id = if safe {
                    crate::Multisig::safe_multi_account_id(&members, threshold).ok()?
                } else {
                    crate::Multisig::multi_account_id(&members, threshold)
                };
                <HashedMultisigPolicy as pallet_multisig::MultisigAccountPolicy<AccountId>>::allows_multisig_dispatch(&ms_id)
                        .then_some(ms_id)
            };
            match ms_call {
                pallet_multisig::Call::as_multi {
                    threshold,
                    other_signatories,
                    maybe_timepoint,
                    call: inner,
                    max_weight,
                } => {
                    if *threshold < 2 {
                        return SudoOverrideMode::None;
                    }
                    let Some(ms_id) = resolve_multisig(other_signatories, *threshold, false) else {
                        return SudoOverrideMode::None;
                    };
                    let ms_mode = multisig_call_mode(
                        origin,
                        &ms_id,
                        *threshold,
                        maybe_timepoint.as_ref(),
                        inner,
                        max_weight,
                    );
                    if ms_mode == SudoOverrideMode::None {
                        return SudoOverrideMode::None;
                    }
                    let inner_mode = classify_sudo_call_inner(
                        &ms_id,
                        inner,
                        sudo_key,
                        &[],
                        depth.saturating_add(1),
                        pq_outer_kind,
                        outer_signer,
                    );
                    combine_sudo_modes(ms_mode, inner_mode)
                }
                pallet_multisig::Call::as_multi_threshold_1 {
                    other_signatories,
                    call: inner,
                } => {
                    let Some(ms_id) = resolve_multisig(other_signatories, 1, false) else {
                        return SudoOverrideMode::None;
                    };
                    classify_sudo_call_inner(
                        &ms_id,
                        inner,
                        sudo_key,
                        &[],
                        depth.saturating_add(1),
                        pq_outer_kind,
                        outer_signer,
                    )
                }
                pallet_multisig::Call::as_multi_safe {
                    threshold,
                    other_signatories,
                    maybe_timepoint,
                    call: inner,
                    max_weight,
                } => {
                    if *threshold < 2 {
                        return SudoOverrideMode::None;
                    }
                    let Some(ms_id) = resolve_multisig(other_signatories, *threshold, true) else {
                        return SudoOverrideMode::None;
                    };
                    let ms_mode = multisig_call_mode(
                        origin,
                        &ms_id,
                        *threshold,
                        maybe_timepoint.as_ref(),
                        inner,
                        max_weight,
                    );
                    if ms_mode == SudoOverrideMode::None {
                        return SudoOverrideMode::None;
                    }
                    let inner_mode = classify_sudo_call_inner(
                        &ms_id,
                        inner,
                        sudo_key,
                        &[],
                        depth.saturating_add(1),
                        pq_outer_kind,
                        outer_signer,
                    );
                    combine_sudo_modes(ms_mode, inner_mode)
                }
                pallet_multisig::Call::as_multi_threshold_1_safe {
                    other_signatories,
                    call: inner,
                } => {
                    let Some(ms_id) = resolve_multisig(other_signatories, 1, true) else {
                        return SudoOverrideMode::None;
                    };
                    classify_sudo_call_inner(
                        &ms_id,
                        inner,
                        sudo_key,
                        &[],
                        depth.saturating_add(1),
                        pq_outer_kind,
                        outer_signer,
                    )
                }
                _ => SudoOverrideMode::None,
            }
        }
        _ => SudoOverrideMode::None,
    }
}

fn multisig_call_mode(
    origin: &AccountId,
    multisig_id: &AccountId,
    threshold: u16,
    maybe_timepoint: Option<&pallet_multisig::Timepoint<crate::BlockNumber>>,
    inner: &RuntimeCall,
    max_weight: &crate::Weight,
) -> SudoOverrideMode {
    use frame_support::dispatch::GetDispatchInfo;
    let call_hash = sp_core::hashing::blake2_256(&inner.encode());
    match pallet_multisig::Multisigs::<Runtime>::get(multisig_id, call_hash) {
        Some(pending) => {
            let Some(tp) = maybe_timepoint else {
                return SudoOverrideMode::None;
            };
            if pending.when != *tp {
                return SudoOverrideMode::None;
            }
            let existing_approvals = pending.approvals.len() as u16;
            let already_approved = pending.approvals.binary_search(origin).is_ok();
            let approvals = if !already_approved && existing_approvals < threshold {
                existing_approvals.saturating_add(1)
            } else {
                existing_approvals
            };
            if approvals >= threshold {
                if inner.get_dispatch_info().call_weight.all_lte(*max_weight) {
                    SudoOverrideMode::Full
                } else {
                    SudoOverrideMode::None
                }
            } else if already_approved {
                SudoOverrideMode::None
            } else {
                SudoOverrideMode::DisabledPauseOnly
            }
        }
        None => {
            if maybe_timepoint.is_none() {
                SudoOverrideMode::DisabledPauseOnly
            } else {
                SudoOverrideMode::None
            }
        }
    }
}

/// Wire-independent context, reconstructed exclusively from the signer address.
/// Post-quantum headers are boxed to keep transaction-extension stack frames small.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AccountAuthorization {
    V1(subtensor_hashed::SignerAddress),
    MlDsa(Box<subtensor_hashed::mldsa::Header>),
    Falcon(Box<subtensor_hashed::falcon::Header>),
}

impl AccountAuthorization {
    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Self, codec::Error> {
        match bytes.len() {
            subtensor_hashed::SignerAddress::ENCODED_LEN => {
                subtensor_hashed::SignerAddress::from_bytes(bytes).map(Self::V1)
            }
            subtensor_hashed::mldsa::SignerAddress::ENCODED_LEN => {
                let address = subtensor_hashed::mldsa::SignerAddress::from_bytes(bytes)?;
                Ok(Self::MlDsa(Box::new(address.header())))
            }
            subtensor_hashed::falcon::PROOF_LEN_512 | subtensor_hashed::falcon::PROOF_LEN_1024 => {
                let address = subtensor_hashed::falcon::SignerAddress::from_bytes(bytes)?;
                Ok(Self::Falcon(Box::new(address.header())))
            }
            _ => Err("Invalid hashed signer address length".into()),
        }
    }

    pub(crate) fn account(&self) -> AccountId {
        AccountId::new(match self {
            Self::V1(address) => address.account,
            Self::MlDsa(address) => address.account,
            Self::Falcon(address) => address.account,
        })
    }

    fn generation(&self) -> u64 {
        match self {
            Self::V1(address) => address.generation,
            Self::MlDsa(address) => address.generation,
            Self::Falcon(address) => address.generation,
        }
    }

    pub(crate) fn is_stateless_fixed(&self) -> bool {
        match self {
            Self::V1(_) => false,
            Self::MlDsa(address) => address.algorithm == subtensor_hashed::mldsa::FIXED_ALGORITHM,
            Self::Falcon(address) => subtensor_hashed::falcon::is_fixed_profile(address.algorithm),
        }
    }

    pub(crate) fn is_pq_account(&self) -> bool {
        matches!(self, Self::MlDsa(_) | Self::Falcon(_))
    }

    pub(crate) fn is_off_curve_stateless_fixed(&self) -> bool {
        self.is_stateless_fixed()
            && subtensor_hashed::mldsa::rejects_legacy_public_keys(self.account().as_ref())
    }

    pub(crate) fn pq_outer_signer_kind(&self) -> PqOuterSignerKind {
        if !self.is_pq_account() {
            PqOuterSignerKind::None
        } else if !self.is_stateless_fixed() {
            PqOuterSignerKind::RotatingPq
        } else if subtensor_hashed::mldsa::rejects_legacy_public_keys(self.account().as_ref()) {
            PqOuterSignerKind::StatelessFixed
        } else {
            PqOuterSignerKind::None
        }
    }
}

/// A verified, registered V1 signer retains its rolling route during the EC freeze.
pub(crate) fn v1_pause_exception(account: &AccountId) -> bool {
    pallet_pq_keys::EcFrozen::<Runtime>::get() || crate::PqKeys::is_migrated(account)
}

pub(crate) fn v1_authorization_weight(
    scheme: subtensor_hashed::Scheme,
    generation: u64,
    len: u32,
) -> Weight {
    type Weights = <Runtime as pallet_hashed_accounts::Config>::WeightInfo;
    let base = match scheme {
        subtensor_hashed::Scheme::Sr25519 => Weights::authorize(len),
        subtensor_hashed::Scheme::Ed25519 => Weights::authorize_ed25519(len),
    };
    if generation == 0 {
        base.saturating_add(Weights::register())
    } else {
        base
    }
}

pub(crate) fn mldsa_authorization_weight(profile: u8, generation: u64, len: u32) -> Weight {
    type Weights = <Runtime as pallet_hashed_accounts::Config>::WeightInfo;
    match profile {
        subtensor_hashed::mldsa::ALGORITHM => {
            let base = Weights::authorize_mldsa65(len).max(Weights::authorize_mldsa65_invalid(len));
            if generation == 0 {
                base.saturating_add(Weights::register_mldsa65())
            } else {
                base
            }
        }
        subtensor_hashed::mldsa::FIXED_ALGORITHM => {
            Weights::authorize_fixed_mldsa65(len).max(Weights::authorize_fixed_mldsa65_invalid(len))
        }
        _ => Weight::MAX,
    }
}

/// Charge each Falcon parameter set independently, including invalid proofs and
/// worst-case registration weight on generation 0 for off-curve rotating accounts.
pub(crate) fn falcon_authorization_weight(profile: u8, generation: u64, len: u32) -> Weight {
    type Weights = <Runtime as pallet_hashed_accounts::Config>::WeightInfo;
    match profile {
        subtensor_hashed::falcon::ALGORITHM_512 => {
            let base =
                Weights::authorize_falcon512(len).max(Weights::authorize_falcon512_invalid(len));
            if generation == 0 {
                base.saturating_add(Weights::register_falcon())
            } else {
                base
            }
        }
        subtensor_hashed::falcon::ALGORITHM_1024 => {
            let base =
                Weights::authorize_falcon1024(len).max(Weights::authorize_falcon1024_invalid(len));
            if generation == 0 {
                base.saturating_add(Weights::register_falcon())
            } else {
                base
            }
        }
        subtensor_hashed::falcon::FIXED_ALGORITHM_512 => Weights::authorize_fixed_falcon512(len)
            .max(Weights::authorize_fixed_falcon512_invalid(len)),
        subtensor_hashed::falcon::FIXED_ALGORITHM_1024 => Weights::authorize_fixed_falcon1024(len)
            .max(Weights::authorize_fixed_falcon1024_invalid(len)),
        _ => Weight::MAX,
    }
}

pub enum ValidatedAuthorization {
    V1(pallet_hashed_accounts::ValidatedProof),
    MlDsa(pallet_hashed_accounts::ValidatedMlDsaProof),
}

impl ValidatedAuthorization {
    fn is_auto_register(&self) -> bool {
        match self {
            Self::V1(ticket) => ticket.is_auto_register(),
            Self::MlDsa(ticket) => ticket.is_auto_register(),
        }
    }
}

/// SCALE-transparent: the signed extension fields and metadata are unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking)]
pub struct AccountTxExtension(
    pub TxExtension,
    #[codec(skip)] pub(crate) Option<AccountAuthorization>,
    #[codec(skip)] pub(crate) Option<pallet_hashed_accounts::ValidatedMlDsaProof>,
);
impl TypeInfo for AccountTxExtension {
    type Identity = Self;
    fn type_info() -> scale_info::Type {
        TxExtension::<false>::type_info()
    }
}
impl From<TxExtension> for AccountTxExtension {
    fn from(value: TxExtension) -> Self {
        Self(value, None, None)
    }
}
fn authorized_extension(extension: TxExtension) -> TxExtension<true> {
    let (system, (payment, sudo, shield, subtensor, drand, pq_binding), metadata) = extension;
    (
        system,
        (
            payment.with_account_authorization(),
            sudo,
            shield,
            subtensor,
            drand,
            pq_binding,
        ),
        metadata,
    )
}

fn extract_registration_deposit_ceiling_inner(
    call: &RuntimeCall,
    depth: usize,
) -> Option<crate::TaoBalance> {
    if depth >= MAX_SUDO_WRAPPER_DEPTH {
        return None;
    }
    match call {
        RuntimeCall::HashedAccounts(pallet_hashed_accounts::Call::check_registration_deposit {
            max_deposit,
        }) => Some(*max_deposit),
        RuntimeCall::Utility(crate::pallet_utility::Call::batch_all { calls }) => {
            calls.first().and_then(|first| {
                extract_registration_deposit_ceiling_inner(first, depth.saturating_add(1))
            })
        }
        _ => None,
    }
}

fn extract_registration_deposit_ceiling(call: &RuntimeCall) -> Option<crate::TaoBalance> {
    extract_registration_deposit_ceiling_inner(call, 0)
}

fn ensure_auto_register_deposit_within_ceiling(
    call: &RuntimeCall,
) -> Result<(), TransactionValidityError> {
    if let Some(max_deposit) = extract_registration_deposit_ceiling(call) {
        let current = pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::get();
        ensure!(current <= max_deposit, InvalidTransaction::Payment);
    }
    Ok(())
}

fn ensure_deposit_guarded_shield_valid(
    era: sp_runtime::generic::Era,
    call: &RuntimeCall,
) -> Result<(), TransactionValidityError> {
    let unwrapped = crate::hashed_extrinsic::unwrap_deposit_guarded_call(call);
    if core::ptr::eq(unwrapped, call) {
        return Ok(());
    }
    if let Some(ciphertext) = crate::MevShield::carrier_ciphertext_in(unwrapped) {
        let era_too_long = match era {
            sp_runtime::generic::Era::Immortal => true,
            sp_runtime::generic::Era::Mortal(period, _) => period > 8,
        };
        if era_too_long {
            return Err(InvalidTransaction::Stale.into());
        }
        if stp_shield::ShieldedTransaction::parse(ciphertext).is_none() {
            return Err(
                subtensor_runtime_common::CustomTransactionError::FailedShieldedTxParsing.into(),
            );
        }
    }
    Ok(())
}

impl TransactionExtension<RuntimeCall> for AccountTxExtension {
    const IDENTIFIER: &'static str = "AccountTxExtension";
    type Implicit = <TxExtension as TransactionExtension<RuntimeCall>>::Implicit;
    type Val = (
        <TxExtension as TransactionExtension<RuntimeCall>>::Val,
        Option<ValidatedAuthorization>,
    );
    type Pre = <TxExtension as TransactionExtension<RuntimeCall>>::Pre;

    fn implicit(&self) -> Result<Self::Implicit, TransactionValidityError> {
        self.0.implicit()
    }
    fn metadata() -> Vec<TransactionExtensionMetadata> {
        TxExtension::<false>::metadata()
    }
    fn weight(&self, call: &RuntimeCall) -> Weight {
        if let Some(address) = &self.1 {
            let len = u32::try_from(call.encoded_size()).unwrap_or(u32::MAX);
            let auth = match address {
                AccountAuthorization::V1(address) => {
                    v1_authorization_weight(address.scheme, address.generation, len)
                }
                AccountAuthorization::MlDsa(header) => {
                    mldsa_authorization_weight(header.algorithm, header.generation, len)
                }
                AccountAuthorization::Falcon(header) => {
                    falcon_authorization_weight(header.algorithm, header.generation, len)
                }
            };
            self.0.weight(call).saturating_add(auth)
        } else {
            // Preserve Frontier's ordinary signed-v4 fee policy.
            <Runtime as frame_system::Config>::DbWeight::get().reads(3)
        }
    }
    fn validate(
        &self,
        origin: RuntimeOrigin,
        call: &RuntimeCall,
        info: &DispatchInfoOf<RuntimeCall>,
        len: usize,
        implicit: Self::Implicit,
        implication: &impl Implication,
        source: TransactionSource,
    ) -> ValidateResult<Self::Val, RuntimeCall> {
        ensure_deposit_guarded_shield_valid(self.0.0.4.0, call)?;
        if let Some(address) = &self.1 {
            let account = address.account();
            ensure!(
                frame_system::ensure_signed(origin.clone()).ok().as_ref() == Some(&account),
                InvalidTransaction::BadSigner
            );
            let stateless = address.is_stateless_fixed();
            let pq_kind = address.pq_outer_signer_kind();
            let sudo_mode = classify_sudo_call_with_signer_kind(&account, call, pq_kind);
            ensure!(
                !crate::PqKeys::is_bound(&account),
                InvalidTransaction::BadSigner
            );
            let ticket = if stateless && let Some(cached) = &self.2 {
                ensure!(
                    sudo_mode.allows_disabled_pause()
                        || <Runtime as pallet_hashed_accounts::Config>::Enabled::get(),
                    InvalidTransaction::BadProof
                );
                if !sudo_mode.is_full()
                    && !crate::HashedAccounts::is_registered_mldsa(&account)
                    && !subtensor_hashed::mldsa::rejects_legacy_public_keys(account.as_ref())
                {
                    return Err(InvalidTransaction::BadProof.into());
                }
                ValidatedAuthorization::MlDsa(cached.clone())
            } else {
                match address {
                    AccountAuthorization::V1(address) => {
                        let v1_mode = if sudo_mode == SudoOverrideMode::None
                            && crate::HashedAccounts::is_registered(&account)
                            && v1_pause_exception(&account)
                        {
                            SudoOverrideMode::DisabledPauseOnly
                        } else {
                            sudo_mode
                        };
                        crate::HashedAccounts::check_authorization_with_mode(
                            &account,
                            address.scheme,
                            &address.public_key,
                            address.generation,
                            address.next_commitment,
                            v1_mode,
                        )
                        .map(ValidatedAuthorization::V1)
                    }
                    AccountAuthorization::Falcon(address) => {
                        crate::HashedAccounts::check_mldsa_authorization_with_mode(
                            &account,
                            address.algorithm,
                            &address.public_key,
                            address.generation,
                            address.next_commitment,
                            sudo_mode,
                        )
                        .map(ValidatedAuthorization::MlDsa)
                    }
                    AccountAuthorization::MlDsa(address) => {
                        crate::HashedAccounts::check_mldsa_authorization_with_mode(
                            &account,
                            address.algorithm,
                            &address.public_key,
                            address.generation,
                            address.next_commitment,
                            sudo_mode,
                        )
                        .map(ValidatedAuthorization::MlDsa)
                    }
                }
                .map_err(|_| InvalidTransaction::BadProof)?
            };
            let stateless_ctx = address
                .is_off_curve_stateless_fixed()
                .then(|| account.clone());
            let pq_ctx = pq_kind
                .can_act_as_pq_parent()
                .then(|| (account.clone(), pq_kind));
            let will_reserve_deposit = ticket.is_auto_register() && !sudo_mode.is_full();
            if will_reserve_deposit {
                ensure_auto_register_deposit_within_ceiling(call)?;
            }
            let (mut valid, val, origin) = with_stateless_pq_signer(stateless_ctx, || {
                with_pq_outer_signer(pq_ctx, || {
                    let run_validate = || {
                        authorized_extension(self.0.clone()).validate(
                            origin,
                            call,
                            info,
                            len,
                            implicit,
                            implication,
                            source,
                        )
                    };
                    if will_reserve_deposit {
                        let deposit = pallet_hashed_accounts::HashedAccountRegistrationDeposit::<
                            Runtime,
                        >::get();
                        match frame_support::storage::with_transaction::<_, DispatchError, _>(
                            || {
                                let res = match <crate::Balances as frame_support::traits::ReservableCurrency<_>>::reserve(
                                    &account, deposit,
                                ) {
                                    Ok(()) => run_validate(),
                                    Err(_) => Err(InvalidTransaction::Payment.into()),
                                };
                                frame_support::storage::TransactionOutcome::Rollback(Ok(res))
                            },
                        ) {
                            Ok(res) => res,
                            Err(_) => Err(InvalidTransaction::Payment.into()),
                        }
                    } else {
                        run_validate()
                    }
                })
            })?;
            ensure!(
                frame_system::ensure_signed(origin.clone()).ok().as_ref() == Some(&account),
                InvalidTransaction::BadSigner
            );
            if !stateless {
                valid
                    .provides
                    .push((b"hashed-generation", &account, address.generation()).encode());
            }
            Ok((valid, (val, Some(ticket)), origin))
        } else {
            if let Ok(signer) = frame_system::ensure_signed(origin.clone()) {
                ensure!(
                    pallet_pq_keys::is_pq_keys_authorized_account(&signer)
                        || (!crate::HashedAccounts::is_protected(&signer)
                            && !crate::HashedAccounts::is_stateless_pq_authority(&signer)),
                    InvalidTransaction::BadSigner
                );
            }
            self.0
                .validate(origin, call, info, len, implicit, implication, source)
                .map(|(valid, val, origin)| (valid, (val, None), origin))
        }
    }
    fn prepare(
        self,
        (val, ticket): Self::Val,
        origin: &RuntimeOrigin,
        call: &RuntimeCall,
        info: &DispatchInfoOf<RuntimeCall>,
        len: usize,
    ) -> Result<Self::Pre, TransactionValidityError> {
        if let Some(ticket) = ticket {
            let pq_kind = self.1.as_ref().map_or(
                PqOuterSignerKind::None,
                AccountAuthorization::pq_outer_signer_kind,
            );
            let sudo_mode = frame_system::ensure_signed(origin.clone())
                .ok()
                .map_or(SudoOverrideMode::None, |who| {
                    classify_sudo_call_with_signer_kind(&who, call, pq_kind)
                });
            if ticket.is_auto_register() && !sudo_mode.is_full() {
                ensure_auto_register_deposit_within_ceiling(call)?;
            }
            match ticket {
                ValidatedAuthorization::V1(ticket) => {
                    let v1_mode = if sudo_mode == SudoOverrideMode::None
                        && !ticket.is_auto_register()
                        && frame_system::ensure_signed(origin.clone())
                            .ok()
                            .is_some_and(|who| v1_pause_exception(&who))
                    {
                        SudoOverrideMode::DisabledPauseOnly
                    } else {
                        sudo_mode
                    };
                    crate::HashedAccounts::advance_with_mode(&ticket, v1_mode)
                }
                ValidatedAuthorization::MlDsa(ticket) => {
                    crate::HashedAccounts::advance_mldsa_with_mode(&ticket, sudo_mode)
                }
            }
            .map_err(|_| InvalidTransaction::Stale)?;
            authorized_extension(self.0).prepare(val, origin, call, info, len)
        } else {
            self.0.prepare(val, origin, call, info, len)
        }
    }
    fn post_dispatch(
        pre: Self::Pre,
        info: &DispatchInfoOf<RuntimeCall>,
        post: &mut PostDispatchInfo,
        len: usize,
        result: &DispatchResult,
    ) -> Result<(), TransactionValidityError> {
        TxExtension::<false>::post_dispatch(pre, info, post, len, result)
    }
    fn bare_validate(
        call: &RuntimeCall,
        info: &DispatchInfoOf<RuntimeCall>,
        len: usize,
    ) -> TransactionValidity {
        TxExtension::<false>::bare_validate(call, info, len)
    }
    fn bare_validate_and_prepare(
        call: &RuntimeCall,
        info: &DispatchInfoOf<RuntimeCall>,
        len: usize,
    ) -> Result<(), TransactionValidityError> {
        TxExtension::<false>::bare_validate_and_prepare(call, info, len)
    }
    fn bare_post_dispatch(
        info: &DispatchInfoOf<RuntimeCall>,
        post: &mut PostDispatchInfo,
        len: usize,
        result: &DispatchResult,
    ) -> Result<(), TransactionValidityError> {
        TxExtension::<false>::bare_post_dispatch(info, post, len, result)
    }
}

pub struct PqBindingGuard;
impl pallet_pq_keys::BindGuard for PqBindingGuard {
    fn ensure_can_bind(account: &AccountId) -> DispatchResult {
        ensure!(
            crate::HashedAccounts::authentication_kind(account)
                == pallet_hashed_accounts::AuthenticationKind::Ordinary
                && !crate::HashedAccounts::is_stateless_pq_authority(account),
            pallet_pq_keys::Error::<Runtime>::BindingNotAllowed
        );
        Ok(())
    }

    fn ensure_ec_bind(account: &AccountId) -> DispatchResult {
        Self::ensure_can_bind(account)?;
        check_pq_authority_preconditions(account)
    }

    fn ensure_h160_ec_bind(address: sp_core::H160, account: &AccountId) -> DispatchResult {
        use pallet_evm::AddressMapping;
        use pallet_pq_keys::MigrationAccountState;
        use sp_runtime::traits::Zero;

        Self::ensure_can_bind(account)?;
        ensure!(
            account == &crate::evm_origin::HashedAddressMapping::into_account_id(address)
                && crate::evm_origin::hashed_owner(&address).is_none(),
            pallet_pq_keys::Error::<Runtime>::IncompatibleEvmMapping
        );
        ensure!(
            PqMigrationAccountState::has_state(account)
                || !pallet_evm::AccountNonces::<Runtime>::get(account).is_zero()
                || frame_system::Pallet::<Runtime>::sufficients(account) > 0,
            pallet_pq_keys::Error::<Runtime>::AccountStateRequired
        );
        Ok(())
    }

    fn on_governance_recovery(account: &AccountId) {
        revoke_all_proxies(account);
    }

    fn sudo_account() -> Option<AccountId> {
        pallet_sudo::Key::<Runtime>::get()
    }

    fn on_authority_changed(account: &AccountId) {
        revoke_incompatible_proxies(account);
        crate::LimitOrders::revoke_live_approvals(account);
        subtensor_precompiles::StakingPrecompileV2::<Runtime>::revoke_allowances(account);

        // An unaliased native account can also call EVM from its first 20 bytes.
        // The precompile maps that address to a separate legacy backing account.
        let address = sp_core::H160::from_slice(&AsRef::<[u8; 32]>::as_ref(account)[..20]);
        if !address.is_zero()
            && !pallet_pq_keys::MigratedH160::<Runtime>::contains_key(address)
            && !pallet_pq_keys::PqCommitmentOfH160::<Runtime>::contains_key(address)
            && !pallet_pq_keys::PqKeyOfH160::<Runtime>::contains_key(address)
            && crate::evm_origin::hashed_owner(&address).is_none()
        {
            let backing = crate::evm_origin::legacy_backing_account(address);
            if backing != *account {
                subtensor_precompiles::StakingPrecompileV2::<Runtime>::revoke_allowances(&backing);
            }
        }
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn setup_freeze_benchmark() -> DispatchResult {
        use pallet_hashed_accounts::{
            DerivedAuthorities, DerivedAuthorityRecord, DerivedDescriptor, MAX_DERIVED_DEPTH,
            MAX_DERIVED_NODES,
        };
        // The shared benchmark graph is a 100-of-100 quorum with 1,023
        // expanded nodes and depth 15. Its outer derivative reaches both limits.
        let parent = setup_pq_benchmark_graph(&AccountId::new([0x53; 32]))?;
        // Deep routes need a signer that remains enabled without the paused-wallet override.
        let public = pallet_pq_keys::ml_dsa_65_public_from_seed(&[0x53; 32]);
        let bound: pallet_pq_keys::PqPublicKey<Runtime> = pallet_pq_keys::BoundPqKey {
            scheme: pallet_pq_keys::PqScheme::MlDsa65,
            public: public
                .to_vec()
                .try_into()
                .map_err(|_| DispatchError::Other("BenchmarkPublicKeyBound"))?,
        };
        for leaf in pallet_hashed_accounts::MlDsaAccounts::<Runtime>::iter_keys() {
            pallet_pq_keys::PqKeyOf::<Runtime>::insert(leaf, &bound);
        }
        let descriptor = DerivedDescriptor::Derivative {
            parent: parent.clone(),
            index: 0,
        };
        let sudo_key = descriptor.account_id();
        DerivedAuthorities::<Runtime>::insert(
            &sudo_key,
            DerivedAuthorityRecord {
                descriptor,
                pq_dependencies: alloc::vec![parent]
                    .try_into()
                    .map_err(|_| DispatchError::Other("BenchmarkProofBound"))?,
                depth: MAX_DERIVED_DEPTH,
                nodes: MAX_DERIVED_NODES,
            },
        );
        pallet_hashed_accounts::VerifiedDerivedPq::<Runtime>::insert(&sudo_key, ());
        pallet_sudo::Key::<Runtime>::put(sudo_key);
        Ok(())
    }

    fn ensure_can_freeze() -> DispatchResult {
        ensure_freeze_sudo(pallet_sudo::Key::<Runtime>::get().as_ref())
    }
}

impl pallet_pq_keys::RotatingAccountBinder for PqBindingGuard {
    fn is_rotating_bound(account: &AccountId) -> bool {
        crate::HashedAccounts::is_registered(account)
    }

    fn bind_rotating_in_place(
        account: &AccountId,
        descriptor: subtensor_hashed::Descriptor,
    ) -> DispatchResult {
        crate::HashedAccounts::migrate_classical_in_place(account, descriptor)
    }
}

pub(crate) fn ensure_freeze_sudo(key: Option<&AccountId>) -> DispatchResult {
    let mut remaining = pallet_hashed_accounts::MAX_DERIVED_NODES;
    ensure!(
        key.is_some_and(|account| can_authorize_during_freeze(account, 0, &mut remaining)),
        pallet_pq_keys::Error::<Runtime>::SudoNotPqProtected
    );
    Ok(())
}

/// A multisig must be able to collect its full threshold after freezing. A
/// protected quorum only proves that at least one member is PQ-authenticated.
fn can_authorize_during_freeze(account: &AccountId, depth: u8, remaining: &mut u32) -> bool {
    use pallet_hashed_accounts::{DerivedAuthorities, DerivedDescriptor};
    if depth > pallet_hashed_accounts::MAX_DERIVED_DEPTH || *remaining == 0 {
        return false;
    }
    *remaining -= 1;
    if crate::PqKeys::is_non_ecc_pq_bound(account) {
        return true;
    }
    if crate::HashedAccounts::is_registered_mldsa(account)
        || crate::HashedAccounts::is_stateless_pq_authority(account)
        || is_current_pq_outer_signer(account)
    {
        // Paused hashed signers need the Sudo override, including its terminal call.
        return usize::from(depth) < MAX_SUDO_WRAPPER_DEPTH;
    }
    let Some(record) = DerivedAuthorities::<Runtime>::get(account) else {
        return false;
    };
    match record.descriptor {
        DerivedDescriptor::Multisig {
            threshold,
            signatories,
        } => {
            <HashedMultisigPolicy as pallet_multisig::MultisigAccountPolicy<AccountId>>::allows_multisig_dispatch(account)
                && signatories
                    .iter()
                    .filter(|signer| can_authorize_during_freeze(signer, depth + 1, remaining))
                    .take(usize::from(threshold))
                    .count()
                    == usize::from(threshold)
        }
        DerivedDescriptor::Derivative { parent, .. } => {
            <HashedDerivedPolicy as crate::pallet_utility::DerivedAccountPolicy<AccountId>>::allows_derived_dispatch(account)
                && can_authorize_during_freeze(&parent, depth + 1, remaining)
        }
        DerivedDescriptor::PureProxy { .. } => {
            // The original grant may have been removed or replaced. An active
            // zero-delay Any grant permits recovery without a prior announcement.
            crate::pallet_proxy::Proxies::<Runtime>::get(account)
                .0
                .iter()
                .any(|grant| {
                    grant.proxy_type == crate::ProxyType::Any
                        && grant.delay == 0
                        && compatible_authority(account, &grant.delegate)
                        && can_authorize_during_freeze(&grant.delegate, depth + 1, remaining)
                })
        }
    }
}

/// Whether `account` retains an active signing or derived-PQ control route while
/// `EcFrozen` is enabled (so it can still manage or cancel pre-existing authorizations).
pub(crate) fn account_active_during_freeze(account: &AccountId) -> bool {
    if crate::PqKeys::is_non_ecc_pq_bound(account)
        || crate::PqKeys::is_migrated(account)
        || crate::HashedAccounts::is_registered(account)
        || crate::HashedAccounts::is_registered_mldsa(account)
        || crate::HashedAccounts::is_stateless_pq_authority(account)
    {
        return true;
    }
    let mut remaining = pallet_hashed_accounts::MAX_DERIVED_NODES;
    can_authorize_during_freeze(account, 0, &mut remaining)
}

/// External committed accounts include rolling ECC signers. Only non-ECC
/// bindings can serve as permanent PQ dependencies or PQ-required delegates.
pub struct PqKeysExternalAuthority;
impl frame_support::traits::Contains<AccountId> for PqKeysExternalAuthority {
    fn contains(account: &AccountId) -> bool {
        crate::PqKeys::is_non_ecc_pq_bound(account)
    }
}
impl pallet_hashed_accounts::ExternalAuthority for PqKeysExternalAuthority {
    fn is_committed(account: &AccountId) -> bool {
        crate::PqKeys::is_bound(account)
    }

    fn pq_query_weight() -> Weight {
        <<Runtime as pallet_pq_keys::Config>::WeightInfo as pallet_pq_keys::weights::WeightInfo>::check_pq_binding()
            .saturating_mul(2)
    }
}

pub struct PqMigrationAccountState;
impl pallet_pq_keys::MigrationAccountState for PqMigrationAccountState {
    fn has_state(account: &AccountId) -> bool {
        use sp_runtime::traits::Zero;
        let has_gamma = |netuid| {
            !pallet_subtensor::GammaBalances::<Runtime>::get(netuid, account).is_zero()
                || pallet_subtensor::ColdkeyGammaHotkeys::<Runtime>::contains_key(netuid, account)
        };
        frame_system::Pallet::<Runtime>::providers(account) > 0
            || frame_system::Pallet::<Runtime>::sufficients(account) > 0
            || !pallet_evm::AccountNonces::<Runtime>::get(account).is_zero()
            || pallet_subtensor::Owner::<Runtime>::contains_key(account)
            || !pallet_subtensor::StakingHotkeys::<Runtime>::get(account).is_empty()
            || !pallet_subtensor::OwnedHotkeys::<Runtime>::get(account).is_empty()
            || pallet_pq_keys::PqCommitmentOf::<Runtime>::contains_key(account)
            || pallet_sudo::Key::<Runtime>::get().as_ref() == Some(account)
            || pallet_subtensor::HotkeySwapBasketCredits::<Runtime>::iter_key_prefix(account)
                .next()
                .is_some()
            || pallet_subtensor::NetworksAdded::<Runtime>::iter_keys().any(has_gamma)
            // A dissolving subnet leaves the live index before its holdings are cleared.
            || pallet_subtensor::DissolveCleanupQueue::<Runtime>::get().into_iter().any(has_gamma)
    }
}

#[cfg(test)]
mod pq_migration_policy_tests {
    use super::*;
    use frame_support::assert_ok;
    use pallet_pq_keys::{BindGuard, MigrationAccountState};

    #[cfg(feature = "runtime-benchmarks")]
    #[test]
    #[allow(clippy::expect_used)]
    fn freeze_benchmark_reaches_both_governance_graph_bounds() {
        sp_io::TestExternalities::default().execute_with(|| {
            assert_ok!(PqBindingGuard::setup_freeze_benchmark());
            let sudo = pallet_sudo::Key::<Runtime>::get().expect("benchmark Sudo key");
            let record = pallet_hashed_accounts::DerivedAuthorities::<Runtime>::get(&sudo)
                .expect("benchmark authority graph");
            assert_eq!(
                pallet_hashed_accounts::MlDsaAccounts::<Runtime>::iter_keys().count(),
                100
            );
            assert_eq!(record.depth, pallet_hashed_accounts::MAX_DERIVED_DEPTH);
            assert_eq!(record.nodes, pallet_hashed_accounts::MAX_DERIVED_NODES);
            assert_ok!(crate::PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
        });
    }

    // PROTECTED_REGRESSION: wallets funded solely by gamma or a basket claim must regain authorization in an EC freeze; changes require explicit human approval.
    #[test]
    fn claim_only_and_gamma_only_wallets_can_migrate_with_a_real_receipt()
    -> Result<(), DispatchError> {
        use subtensor_runtime_common::{GammaBalance, NetUid};
        let receipt = include_bytes!(
            "../../pallets/pq-keys/src/fixtures/r0-hashed-v1-mini-secret-succinct.borsh"
        );
        let descriptor = subtensor_hashed::Descriptor::decode(
            &mut include_bytes!(
                "../../pallets/pq-keys/src/fixtures/r0-hashed-v1-mini-secret-descriptor.bin"
            )
            .as_slice(),
        )
        .map_err(|_| DispatchError::Other("fixture descriptor"))?;
        let journal = include_bytes!(
            "../../pallets/pq-keys/src/fixtures/r0-hashed-v1-mini-secret-journal.bin"
        );
        let account = AccountId::new(
            journal
                .first_chunk::<32>()
                .copied()
                .ok_or(DispatchError::Other("fixture account"))?,
        );
        let genesis = sp_core::H256::from(
            journal
                .last_chunk::<32>()
                .copied()
                .ok_or(DispatchError::Other("fixture genesis"))?,
        );
        for gamma in [true, false] {
            sp_io::TestExternalities::default().execute_with(|| -> DispatchResult {
                frame_system::BlockHash::<Runtime>::insert(0u32, genesis);
                pallet_pq_keys::EcFrozen::<Runtime>::put(true);
                let netuid = NetUid::from(1);
                let hotkey = AccountId::new([2; 32]);
                let balance = GammaBalance::from(42u64);
                assert!(!PqMigrationAccountState::has_state(&account));
                if gamma {
                    pallet_subtensor::NetworksAdded::<Runtime>::insert(netuid, true);
                    pallet_subtensor::GammaBalances::<Runtime>::insert(netuid, &account, balance);
                } else {
                    pallet_subtensor::HotkeySwapBasketCredits::<Runtime>::insert(
                        &account,
                        &hotkey,
                        (),
                    );
                }
                crate::PqKeys::migrate_with_proof(
                    RuntimeOrigin::none(),
                    account.clone(),
                    descriptor,
                    receipt
                        .to_vec()
                        .try_into()
                        .map_err(|_| DispatchError::Other("fixture receipt bound"))?,
                )?;
                assert!(pallet_pq_keys::MigratedAccounts::<Runtime>::contains_key(
                    &account
                ));
                assert_eq!(
                    pallet_hashed_accounts::Accounts::<Runtime>::get(&account)
                        .map(|record| record.descriptor),
                    Some(descriptor)
                );
                if gamma {
                    assert_eq!(
                        pallet_subtensor::GammaBalances::<Runtime>::get(netuid, &account),
                        balance
                    );
                } else {
                    assert!(
                        pallet_subtensor::HotkeySwapBasketCredits::<Runtime>::contains_key(
                            &account, &hotkey
                        )
                    );
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    // PROTECTED_REGRESSION: enabling freeze must preserve a reachable unfreeze call for Sudo; changes require explicit human approval.
    #[test]
    fn freeze_requires_a_reachable_paused_sudo_route() -> Result<(), DispatchError> {
        use pallet_hashed_accounts::{
            DerivedAuthorities, DerivedAuthorityRecord, DerivedDescriptor,
        };
        sp_io::TestExternalities::default().execute_with(|| {
            let leaf = AccountId::new([18; 32]);
            pallet_hashed_accounts::MlDsaAccounts::<Runtime>::insert(
                &leaf,
                pallet_hashed_accounts::MlDsaAccountRecord {
                    descriptor: subtensor_hashed::mldsa::Descriptor {
                        version: 2,
                        algorithm: 4,
                        initial_commitment: [5; 64],
                    },
                    generation: 0,
                    commitment: [5; 64],
                },
            );
            let insert = |descriptor: DerivedDescriptor,
                          parent: &AccountId,
                          depth: u8|
             -> Result<AccountId, DispatchError> {
                let id = descriptor.account_id();
                DerivedAuthorities::<Runtime>::insert(
                    &id,
                    DerivedAuthorityRecord {
                        descriptor,
                        pq_dependencies: alloc::vec![parent.clone()]
                            .try_into()
                            .map_err(|_| DispatchError::Other("too many dependencies"))?,
                        depth,
                        nodes: u32::from(depth).saturating_add(1),
                    },
                );
                Ok(id)
            };
            let mut parent = leaf.clone();
            for depth in 1..=MAX_SUDO_WRAPPER_DEPTH as u8 {
                parent = insert(
                    DerivedDescriptor::Derivative {
                        parent: parent.clone(),
                        index: 0,
                    },
                    &parent,
                    depth,
                )?;
                assert_eq!(
                    ensure_freeze_sudo(Some(&parent)).is_ok(),
                    usize::from(depth) < MAX_SUDO_WRAPPER_DEPTH
                );
            }
            let proxy = insert(
                DerivedDescriptor::PureProxy {
                    spawner: leaf.clone(),
                    proxy_type: crate::ProxyType::Any
                        .encode()
                        .try_into()
                        .map_err(|_| DispatchError::Other("invalid proxy type"))?,
                    index: 0,
                    height: 1,
                    extrinsic_index: 0,
                },
                &leaf,
                1,
            )?;
            for delay in [2, 0] {
                crate::pallet_proxy::Proxies::<Runtime>::mutate(&proxy, |(grants, _)| {
                    grants.clear();
                    grants
                        .try_push(crate::pallet_proxy::ProxyDefinition {
                            delegate: leaf.clone(),
                            proxy_type: crate::ProxyType::Any,
                            delay,
                        })
                        .map_err(|_| DispatchError::Other("too many grants"))
                })?;
                assert_eq!(ensure_freeze_sudo(Some(&proxy)).is_ok(), delay == 0);
            }
            Ok(())
        })
    }

    #[test]
    fn registered_unfunded_hotkey_has_migration_state() {
        sp_io::TestExternalities::default().execute_with(|| {
            let coldkey = AccountId::new([41; 32]);
            let hotkey = AccountId::new([42; 32]);
            assert!(!PqMigrationAccountState::has_state(&hotkey));
            assert_ok!(crate::SubtensorModule::create_account_if_non_existent(
                &coldkey, &hotkey
            ));
            assert!(PqMigrationAccountState::has_state(&hotkey));
        });
    }

    #[cfg(feature = "try-runtime")]
    #[test]
    fn incremental_derived_and_h160_repairs_pass_immediate_upgrade_checks() {
        use frame_support::traits::{OnRuntimeUpgrade, StorageVersion};
        sp_io::TestExternalities::default().execute_with(|| {
            StorageVersion::new(0).put::<crate::HashedAccounts>();
            StorageVersion::new(0).put::<crate::PqKeys>();
            assert_ok!(crate::HashedAccounts::try_on_runtime_upgrade(true));
            assert_ok!(crate::PqKeys::try_on_runtime_upgrade(true));
            assert!(pallet_hashed_accounts::DerivedPqVerification::<Runtime>::exists());
            assert!(pallet_pq_keys::CommitmentIndexRepair::<Runtime>::exists());
        });
    }

    // Existing PQ owners and delegates must regain use of eligible nested authorities after upgrade.
    // PROTECTED_REGRESSION: changes require explicit human approval.
    #[test]
    #[allow(clippy::expect_used)]
    fn upgrade_restores_valid_derived_authorities_one_record_per_block() {
        use frame_support::traits::{GetStorageVersion, Hooks, StorageVersion};
        use pallet_hashed_accounts::{
            DerivedAuthorities, DerivedAuthorityRecord, DerivedDescriptor, DerivedPqVerification,
            VerifiedDerivedPq,
        };
        use pallet_pq_keys::{KeyAlg, KeyCommitment, PqCommitmentOf};

        sp_io::TestExternalities::default().execute_with(|| {
            let pq = AccountId::new([60; 32]);
            let p384 = AccountId::new([61; 32]);
            let commitment = |alg| KeyCommitment {
                alg,
                hash: sp_core::H256::repeat_byte(5),
            };
            PqCommitmentOf::<Runtime>::insert(&pq, commitment(KeyAlg::MlDsa65));
            PqCommitmentOf::<Runtime>::insert(&p384, commitment(KeyAlg::P384Rolling));
            let insert_legacy = |parent: &AccountId, depth: u8| {
                let descriptor = DerivedDescriptor::Derivative {
                    parent: parent.clone(),
                    index: 0,
                };
                let id = descriptor.account_id();
                DerivedAuthorities::<Runtime>::insert(
                    &id,
                    DerivedAuthorityRecord {
                        descriptor: descriptor.clone(),
                        pq_dependencies: alloc::vec![parent.clone()]
                            .try_into()
                            .expect("one dependency"),
                        depth,
                        nodes: u32::from(depth).saturating_add(1),
                    },
                );
                (id, descriptor)
            };
            let (child, _) = insert_legacy(&pq, 1);
            let (root, _) = insert_legacy(&child, 2);
            let (weak, weak_descriptor) = insert_legacy(&p384, 1);
            StorageVersion::new(0).put::<crate::HashedAccounts>();
            assert!(!compatible_authority(&pq, &root));
            crate::HashedAccounts::on_runtime_upgrade();
            for block in 1..=8 {
                let before = VerifiedDerivedPq::<Runtime>::iter_keys().count();
                crate::HashedAccounts::on_initialize(block);
                let after = VerifiedDerivedPq::<Runtime>::iter_keys().count();
                assert!(after <= before.saturating_add(1));
                if block == 1 {
                    let cursor = DerivedPqVerification::<Runtime>::get();
                    assert!(matches!(cursor, Some((1, Some(_), _))));
                    crate::HashedAccounts::on_runtime_upgrade();
                    assert_eq!(DerivedPqVerification::<Runtime>::get(), cursor);
                }
                if block <= 4 {
                    assert!(!compatible_authority(&pq, &root));
                }
            }
            assert!(compatible_authority(&pq, &child));
            assert!(compatible_authority(&pq, &root));
            assert!(!compatible_authority(&pq, &weak));
            assert!(!DerivedPqVerification::<Runtime>::exists());
            assert_eq!(
                crate::HashedAccounts::on_chain_storage_version(),
                StorageVersion::new(1)
            );
            crate::HashedAccounts::on_runtime_upgrade();
            assert!(!DerivedPqVerification::<Runtime>::exists());

            // A formerly classical dependency can become usable after migration and replay.
            PqCommitmentOf::<Runtime>::insert(&p384, commitment(KeyAlg::MlDsa65));
            pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
            assert_ok!(crate::HashedAccounts::register_derived(
                RuntimeOrigin::signed(weak.clone()),
                weak_descriptor
            ));
            assert!(compatible_authority(&pq, &weak));
        });
    }

    #[test]
    fn external_owner_requires_an_alternative_authority_of_its_own_floor() {
        use pallet_pq_keys::{KeyAlg, KeyCommitment, PqCommitmentOf};
        sp_io::TestExternalities::default().execute_with(|| {
            let rolling = AccountId::new([50; 32]);
            let alternative = AccountId::new([51; 32]);
            let pq = AccountId::new([52; 32]);
            for (account, alg) in [
                (&rolling, KeyAlg::P384Rolling),
                (&alternative, KeyAlg::P384Rolling),
                (&pq, KeyAlg::MlDsa65),
            ] {
                PqCommitmentOf::<Runtime>::insert(
                    account,
                    KeyCommitment {
                        alg,
                        hash: sp_core::H256::repeat_byte(1),
                    },
                );
            }
            assert!(compatible_authority(&rolling, &alternative));
            assert!(compatible_authority(&rolling, &pq));
            assert!(!compatible_authority(&pq, &alternative));
        });
    }

    // PROTECTED_REGRESSION: Sudo must preserve enough live PQ approvals to reverse the ECC freeze; changes require explicit human approval.
    #[test]
    #[allow(clippy::expect_used)]
    fn nested_mixed_sudo_multisig_requires_a_post_freeze_quorum() {
        use frame_support::assert_noop;
        use pallet_hashed_accounts::{
            DerivedAuthorities, DerivedAuthorityRecord, DerivedDescriptor, SecurityFloor,
        };
        use pallet_pq_keys::{KeyAlg, KeyCommitment, PqCommitmentOf};
        sp_io::TestExternalities::default().execute_with(|| {
            let first = AccountId::new([71; 32]);
            let second = AccountId::new([72; 32]);
            let commitment = |alg| KeyCommitment {
                alg,
                hash: sp_core::H256::repeat_byte(4),
            };
            PqCommitmentOf::<Runtime>::insert(&first, commitment(KeyAlg::MlDsa65));
            PqCommitmentOf::<Runtime>::insert(&second, commitment(KeyAlg::P384Rolling));
            assert!(crate::HashedAccounts::authority_meets(
                &second,
                SecurityFloor::Committed
            ));
            assert!(!crate::HashedAccounts::authority_meets(
                &second,
                SecurityFloor::PqRequired
            ));
            let multisig = DerivedDescriptor::Multisig {
                threshold: 2,
                signatories: alloc::vec![first.clone(), second.clone()]
                    .try_into()
                    .expect("two members"),
            };
            let multisig_id = multisig.account_id();
            DerivedAuthorities::<Runtime>::insert(
                &multisig_id,
                DerivedAuthorityRecord {
                    descriptor: multisig,
                    pq_dependencies: alloc::vec![first].try_into().expect("one PQ member"),
                    depth: 1,
                    nodes: 3,
                },
            );
            let outer = DerivedDescriptor::Derivative {
                parent: multisig_id.clone(),
                index: 0,
            };
            let sudo_key = outer.account_id();
            DerivedAuthorities::<Runtime>::insert(
                &sudo_key,
                DerivedAuthorityRecord {
                    descriptor: outer,
                    pq_dependencies: alloc::vec![multisig_id].try_into().expect("one dependency"),
                    depth: 2,
                    nodes: 4,
                },
            );
            // A pre-upgrade record may count its P-384 parent as a PQ leaf.
            let rolling_descriptor = DerivedDescriptor::Derivative {
                parent: second.clone(),
                index: 1,
            };
            let legacy_parent = rolling_descriptor.account_id();
            DerivedAuthorities::<Runtime>::insert(
                &legacy_parent,
                DerivedAuthorityRecord {
                    descriptor: rolling_descriptor,
                    pq_dependencies: alloc::vec![second.clone()]
                        .try_into()
                        .expect("one legacy dependency"),
                    depth: 1,
                    nodes: 2,
                },
            );
            assert!(!crate::HashedAccounts::authority_meets(
                &legacy_parent,
                SecurityFloor::PqRequired
            ));
            pallet_sudo::Key::<Runtime>::put(sudo_key);
            assert_noop!(
                crate::PqKeys::set_ec_frozen(RuntimeOrigin::root(), true),
                pallet_pq_keys::Error::<Runtime>::SudoNotPqProtected
            );
            assert!(!pallet_pq_keys::EcFrozen::<Runtime>::get());
            PqCommitmentOf::<Runtime>::insert(&second, commitment(KeyAlg::MlDsa65));
            assert_ok!(crate::PqKeys::set_ec_frozen(RuntimeOrigin::root(), true));
            assert!(pallet_pq_keys::EcFrozen::<Runtime>::get());
        });
    }

    // PROTECTED_REGRESSION: account-state and classical binding policies stay distinct; changes require explicit human approval.
    #[test]
    fn proof_migrations_require_state_but_not_classical_account_preparation() {
        sp_io::TestExternalities::default().execute_with(|| {
            let account = AccountId::new([37; 32]);
            assert!(!PqMigrationAccountState::has_state(&account));
            assert_ok!(PqBindingGuard::ensure_can_bind(&account));

            pallet_subtensor::StakingHotkeys::<Runtime>::insert(
                &account,
                vec![AccountId::new([38; 32])],
            );
            assert!(PqMigrationAccountState::has_state(&account));
            pallet_subtensor::StakingHotkeys::<Runtime>::remove(&account);
            pallet_subtensor::OwnedHotkeys::<Runtime>::insert(
                &account,
                vec![AccountId::new([38; 32])],
            );
            assert!(PqMigrationAccountState::has_state(&account));
            pallet_subtensor::OwnedHotkeys::<Runtime>::remove(&account);
            pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::insert(
                &account,
                (0_u32, sp_core::H256::repeat_byte(39)),
            );
            assert!(PqBindingGuard::ensure_ec_bind(&account).is_err());
            assert_ok!(PqBindingGuard::ensure_can_bind(&account));
        });
    }
}

pub struct OnHashedRegistered;

/// Read-only authority preconditions checked before installing a PQ identity.
/// Every existing delegate must already have a permanent floor.
///
/// A preexisting classical hotkey owner is allowed: Jacob signed off that
/// classical associate then ML-DSA register (and the reverse) both succeed.
/// `SubtensorModule` still enforces hotkey owner policy at use time, and
/// coldkey swaps keep matching-strength checks via `allows_coldkey_swap`.
fn check_pq_authority_ready_inner(
    account: &AccountId,
    allow_self_proxy: bool,
    check_alias: bool,
    check_proxy_floor: bool,
) -> DispatchResult {
    use pallet_hashed_accounts::SecurityFloor;
    let (proxies, _) = crate::pallet_proxy::Proxies::<Runtime>::get(account);
    ensure!(
        !check_proxy_floor
            || proxies.iter().all(|proxy| {
                (allow_self_proxy && proxy.delegate == *account)
                    || crate::HashedAccounts::authority_meets(
                        &proxy.delegate,
                        SecurityFloor::PqRequired,
                    )
            }),
        DispatchError::Other("MlDsaRequiresPqDelegates")
    );
    ensure!(
        !pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::contains_key(account)
            && !pallet_subtensor::ColdkeySwapDisputes::<Runtime>::contains_key(account),
        DispatchError::Other("MlDsaPendingColdkeySwap")
    );
    ensure!(
        pallet_multisig::Multisigs::<Runtime>::iter_key_prefix(account)
            .next()
            .is_none(),
        DispatchError::Other("MlDsaPendingMultisig")
    );
    // A sponsor cannot erase another account's pending authorizations.
    for proxy in &proxies {
        ensure!(
            crate::Proxy::announcements(proxy.delegate.clone())
                .0
                .iter()
                .all(|announcement| announcement.real() != account),
            DispatchError::Other("MlDsaPendingProxyAnnouncement")
        );
    }
    // A relayer can execute an approved order after the approving proxy is
    // removed. Require live approvals to be cancelled or expire before the
    // account acquires its permanent PQ security floor.
    ensure!(
        pallet_limit_orders::ApprovedOrders::<Runtime>::get(account).is_none_or(|state| {
            let now = crate::Timestamp::get();
            state.orders.values().all(|approval| {
                now > approval.expiry
                    || matches!(
                        approval.status,
                        Some(
                            pallet_limit_orders::OrderStatus::Fulfilled
                                | pallet_limit_orders::OrderStatus::Cancelled
                        )
                    )
            })
        }),
        DispatchError::Other("MlDsaPendingOrderApproval")
    );
    if check_alias {
        crate::evm_origin::check_hashed_alias_available(account)?;
    }
    Ok(())
}

fn check_pq_authority_preconditions(account: &AccountId) -> DispatchResult {
    check_pq_authority_ready_inner(account, false, false, true)
}

fn check_pq_authority_ready(account: &AccountId) -> DispatchResult {
    check_pq_authority_ready_inner(account, false, true, true)
}

/// Reject, rather than silently erase, alternate control routes when installing
/// a new `HashedAccounts` PQ identity, and prepare the permanent EVM alias in
/// the same transaction where `EvmAliases` is written.
fn prepare_pq_authority(account: &AccountId) -> DispatchResult {
    check_pq_authority_ready(account)?;
    crate::evm_origin::prepare_hashed_alias(account)
}

/// An application-scoped bound supplied by Executive through CheckedExtrinsic.
/// Do not infer this from a storage read: even a zero-output `storage::read`
/// clones the complete value in the host's overlay before returning its length.
#[derive(Clone, Copy)]
struct AppliedExtrinsicLength(usize);

struct AppliedExtrinsicLengthGuard(Option<AppliedExtrinsicLength>);
impl Drop for AppliedExtrinsicLengthGuard {
    fn drop(&mut self) {
        frame_support::dispatch_context::with_context::<AppliedExtrinsicLength, _>(|value| {
            if let Some(previous) = self.0 {
                value.set(previous);
            } else {
                value.clear();
            }
        });
    }
}

/// Nested application (including a Shield inner transaction) restores its
/// caller's bound. Ordinary nested pallet dispatch inherits the outer bound.
pub(crate) fn with_registration_extrinsic_length<R>(len: usize, apply: impl FnOnce() -> R) -> R {
    use frame_support::dispatch_context::{run_in_context, with_context};
    run_in_context(|| {
        let previous = with_context::<AppliedExtrinsicLength, _>(|value| {
            let previous = value.get().copied();
            value.set(AppliedExtrinsicLength(len));
            previous
        })
        .flatten();
        let _guard = AppliedExtrinsicLengthGuard(previous);
        apply()
    })
}

// Direct benchmark dispatch lacks CheckedExtrinsic::apply. Cache its synthetic
// storage length once per FRAME dispatch so even a malformed oversized fixture
// cannot force repeated host copies through a nested force_batch.
#[cfg(any(test, feature = "runtime-benchmarks"))]
#[derive(Clone, Copy)]
struct FixtureExtrinsicLength {
    index: u32,
    stored_len: Option<u32>,
}

/// Reject an oversized applied extrinsic before any host storage access. The
/// Executive passes the exact length of the bytes it stores in ExtrinsicData,
/// so an admissible registration needs only the original single value read.
fn bounded_registration_extrinsic(max_len: u32) -> Option<Vec<u8>> {
    let applied_len =
        frame_support::dispatch_context::with_context::<AppliedExtrinsicLength, _>(|value| {
            value.get().map(|value| value.0)
        })
        .flatten();
    if let Some(len) = applied_len {
        if len > max_len as usize {
            return None;
        }
        let encoded =
            crate::System::extrinsic_data(crate::System::extrinsic_index().unwrap_or_default());
        return (encoded.len() == len).then_some(encoded);
    }
    // Benchmarks and runtime unit fixtures call pallet functions directly after
    // installing a synthetic outer extrinsic. Real external extrinsics always
    // enter the applied context, including on nodes compiled with benchmarks.
    // Production fails closed for direct dispatch without that context.
    #[cfg(any(test, feature = "runtime-benchmarks"))]
    {
        bounded_fixture_registration_extrinsic(max_len)
    }
    #[cfg(not(any(test, feature = "runtime-benchmarks")))]
    {
        None
    }
}

#[cfg(any(test, feature = "runtime-benchmarks"))]
fn bounded_fixture_registration_extrinsic(max_len: u32) -> Option<Vec<u8>> {
    use frame_support::{StorageHasher, traits::PalletInfoAccess};
    let index = crate::System::extrinsic_index().unwrap_or_default();
    let mut key =
        frame_support::storage::storage_prefix(crate::System::name().as_bytes(), b"ExtrinsicData")
            .to_vec();
    key.extend_from_slice(&frame_support::Twox64Concat::hash(&index.encode()));
    // The SCALE Vec prefix is included in storage length, but not max_len.
    let max_stored_len = max_len.checked_add(codec::Compact(max_len).encoded_size() as u32)?;
    let read_length = || sp_io::storage::read(&key, &mut [], 0);
    let stored_len =
        frame_support::dispatch_context::with_context::<FixtureExtrinsicLength, _>(|value| {
            if let Some(cached) = value.get().filter(|cached| cached.index == index) {
                return cached.stored_len;
            }
            let stored_len = read_length();
            value.set(FixtureExtrinsicLength { index, stored_len });
            stored_len
        })
        .unwrap_or_else(read_length)?;
    if stored_len > max_stored_len {
        return None;
    }
    let encoded = crate::System::extrinsic_data(index);
    (encoded.len() <= max_len as usize).then_some(encoded)
}

#[cfg(test)]
#[test]
fn registration_outer_size_limits_include_scale_prefix() {
    sp_io::TestExternalities::default().execute_with(|| {
        assert!(bounded_registration_extrinsic(16 * 1024).is_none());
        for limit in [16 * 1024, 64 * 1024] {
            for len in [limit - 1, limit, limit + 1, 7 * 1024 * 1024] {
                crate::System::note_extrinsic(alloc::vec![0; len as usize]);
                let result = with_registration_extrinsic_length(len as usize, || {
                    bounded_registration_extrinsic(limit)
                });
                assert_eq!(result.is_some(), len <= limit);
                if let Some(bytes) = result {
                    assert_eq!(bytes.len(), len as usize);
                }
            }
        }
    });
}

#[cfg(test)]
#[test]
fn oversized_registration_bounds_need_no_externalities_or_extrinsic_copy() {
    // This test deliberately has no TestExternalities. Any storage access,
    // including a length-only read that clones the host value, would panic.
    with_registration_extrinsic_length(7 * 1024 * 1024, || {
        for _ in 0..2_000 {
            assert!(bounded_registration_extrinsic(16 * 1024).is_none());
            assert!(bounded_registration_extrinsic(64 * 1024).is_none());
        }
    });
}

#[cfg(test)]
#[test]
fn registration_extrinsic_length_context_restores_nested_and_finished_scopes() {
    let current = || {
        frame_support::dispatch_context::with_context::<AppliedExtrinsicLength, _>(|value| {
            value.get().map(|value| value.0)
        })
        .flatten()
    };
    assert_eq!(current(), None);
    with_registration_extrinsic_length(7 * 1024 * 1024, || {
        assert_eq!(current(), Some(7 * 1024 * 1024));
        with_registration_extrinsic_length(128, || assert_eq!(current(), Some(128)));
        assert_eq!(current(), Some(7 * 1024 * 1024));
        assert!(bounded_registration_extrinsic(16 * 1024).is_none());
    });
    assert_eq!(current(), None);
    frame_support::dispatch_context::run_in_context(|| {
        let result = std::panic::catch_unwind(|| {
            with_registration_extrinsic_length(999, || panic!("test unwind"));
        });
        assert!(result.is_err());
        assert_eq!(current(), None);
        with_registration_extrinsic_length(7 * 1024 * 1024, || {
            let result = std::panic::catch_unwind(|| {
                with_registration_extrinsic_length(123, || panic!("nested test unwind"));
            });
            assert!(result.is_err());
            assert_eq!(current(), Some(7 * 1024 * 1024));
        });
        assert_eq!(current(), None);
    });
}

impl pallet_hashed_accounts::OnRegister for OnHashedRegistered {
    fn can_auto_register(
        account: &AccountId,
        is_pq: bool,
        v1_scheme: Option<subtensor_hashed::Scheme>,
    ) -> DispatchResult {
        if is_pq {
            return check_pq_authority_ready(account);
        }
        let scheme = v1_scheme.ok_or(DispatchError::Other("InvalidHashedRegistrationContext"))?;
        ensure!(
            pallet_subtensor::Owner::<Runtime>::try_get(account)
                .ok()
                .is_none_or(|owner| authority_satisfies_scheme(scheme, &owner)),
            DispatchError::Other("HashedHotkeyRequiresHashedOwner")
        );
        crate::evm_origin::check_hashed_alias_available(account)
    }

    fn on_auto_register(
        account: &AccountId,
        is_pq: bool,
        v1_scheme: Option<subtensor_hashed::Scheme>,
    ) -> DispatchResult {
        if is_pq {
            return prepare_pq_authority(account);
        }
        let scheme = v1_scheme.ok_or(DispatchError::Other("InvalidHashedRegistrationContext"))?;
        ensure!(
            pallet_subtensor::Owner::<Runtime>::try_get(account)
                .ok()
                .is_none_or(|owner| authority_satisfies_scheme(scheme, &owner)),
            DispatchError::Other("HashedHotkeyRequiresHashedOwner")
        );
        crate::evm_origin::prepare_hashed_alias(account)?;
        crate::Proxy::remove_all_proxy_delegates(account);
        pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::remove(account);
        pallet_subtensor::ColdkeySwapDisputes::<Runtime>::remove(account);
        Ok(())
    }

    fn is_stateless_pq_signer(account: &AccountId) -> bool {
        is_current_stateless_pq_signer(account)
    }

    fn on_record_stateless_pq_parent(account: &AccountId) -> DispatchResult {
        ensure!(
            subtensor_hashed::mldsa::rejects_legacy_public_keys(account.as_ref()),
            DispatchError::Other("OnCurveStatelessPqRequiresRegistration")
        );
        check_pq_authority_ready_inner(account, true, false, false)
    }

    fn on_sponsored_deposit(
        account: &AccountId,
        payer: &AccountId,
        descriptor: &pallet_hashed_accounts::DerivedDescriptor,
    ) -> DispatchResult {
        use sp_runtime::generic::Preamble;
        let invalid = DispatchError::Other("InvalidDerivedDepositConsent");
        let encoded = bounded_registration_extrinsic(64 * 1024).ok_or(invalid)?;
        let mut input = encoded.as_slice();
        let outer = crate::UncheckedExtrinsic::decode(&mut input).map_err(|_| invalid)?;
        ensure!(input.is_empty(), invalid);
        let crate::UncheckedExtrinsic::Legacy(outer) = outer;
        let Preamble::Signed(address, _, _) = outer.0.preamble else {
            return Err(invalid);
        };
        let outer_account = match address {
            crate::Address::Raw(bytes) => AccountAuthorization::from_bytes(&bytes)
                .map_err(|_| invalid)?
                .account(),
            address => {
                <Runtime as frame_system::Config>::Lookup::lookup(address).map_err(|_| invalid)?
            }
        };
        ensure!(
            &outer_account == payer
                && &descriptor.account_id() == account
                && commits_sponsored_registration(&outer.0.function, payer, descriptor, 0),
            invalid
        );
        Ok(())
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn setup_benchmark_sponsored(
        _: &AccountId,
        payer: &AccountId,
        descriptor: &pallet_hashed_accounts::DerivedDescriptor,
    ) -> DispatchResult {
        let mut registration =
            RuntimeCall::HashedAccounts(pallet_hashed_accounts::Call::register_derived_sponsored {
                descriptor: descriptor.clone(),
                deposit_payer: payer.clone(),
            });
        // Place the match at the final permitted depth and after the maximum
        // practical number of tiny calls. A single large remark would measure
        // decoding bytes but omit the recursive consent scan.
        for _ in 0..6 {
            registration = RuntimeCall::Utility(crate::pallet_utility::Call::batch {
                calls: alloc::vec![registration],
            });
        }
        let count = crate::Utility::batched_calls_limit()
            .saturating_sub(2)
            .min(18_000);
        let mut calls = alloc::vec![RuntimeCall::System(frame_system::Call::remark {
            remark: Vec::new(),
        }); count as usize];
        calls.push(RuntimeCall::System(frame_system::Call::remark {
            remark: Vec::new(),
        }));
        calls.push(registration);
        let extension = crate::TxExtension::<false>::decode(&mut &[0u8; 64][..])
            .map_err(|_| DispatchError::Other("DerivedBenchmarkExtension"))?;
        let make_outer = |calls| {
            crate::UncheckedExtrinsic::new_signed(
                RuntimeCall::Utility(crate::pallet_utility::Call::batch { calls }),
                payer.clone().into(),
                crate::Signature::Sr25519(sp_core::sr25519::Signature::from_raw([1; 64])),
                extension.clone(),
            )
        };
        let base = make_outer(calls.clone()).encoded_size();
        let padding = (64usize * 1024)
            .checked_sub(base.saturating_add(3))
            .ok_or(DispatchError::Other("DerivedBenchmarkEnvelopeTooLarge"))?;
        if let Some(RuntimeCall::System(frame_system::Call::remark { remark })) =
            calls.get_mut(count as usize)
        {
            *remark = alloc::vec![0; padding];
        }
        let outer = make_outer(calls);
        ensure!(
            outer.encoded_size() <= 64 * 1024 && outer.encoded_size() >= 64 * 1024 - 3,
            DispatchError::Other("DerivedBenchmarkEnvelopeSize")
        );
        frame_support::storage::unhashed::put(
            sp_core::storage::well_known_keys::EXTRINSIC_INDEX,
            &0u32,
        );
        crate::System::note_extrinsic(outer.encode());
        Ok(())
    }
    fn on_register_mldsa(
        account: &AccountId,
        sponsor: &AccountId,
        _: &subtensor_hashed::mldsa::Descriptor,
    ) -> DispatchResult {
        ensure!(
            account != sponsor,
            DispatchError::Other("InvalidMlDsaSponsor")
        );
        // FRAME authenticated the sponsor, including a normal multisig or proxy
        // origin. The descriptor determines the target; the sponsor gains no key.
        prepare_pq_authority(account)
    }

    fn on_register_derived(
        account: &AccountId,
        sponsor: &AccountId,
        descriptor: &pallet_hashed_accounts::DerivedDescriptor,
    ) -> DispatchResult {
        use pallet_hashed_accounts::DerivedDescriptor;
        // System account reaping cannot prove an identity is unused: stake,
        // contracts and application state may outlive its balance and nonce.
        let consent = match descriptor {
            DerivedDescriptor::Multisig { .. } => account == sponsor,
            DerivedDescriptor::Derivative { parent, .. } => account == sponsor || parent == sponsor,
            DerivedDescriptor::PureProxy { spawner, .. } => {
                account == sponsor || spawner == sponsor
            }
        };
        ensure!(
            consent,
            DispatchError::Other("DerivedProtectionRequiresOwner")
        );
        if let pallet_hashed_accounts::DerivedDescriptor::PureProxy {
            spawner,
            proxy_type,
            height,
            extrinsic_index,
            ..
        } = descriptor
        {
            let mut input = proxy_type.as_slice();
            let decoded = crate::ProxyType::decode(&mut input)
                .map_err(|_| DispatchError::Other("InvalidProtectedProxyType"))?;
            ensure!(
                input.is_empty() && decoded.encode().as_slice() == proxy_type.as_slice(),
                DispatchError::Other("InvalidProtectedProxyType")
            );
            // Sponsored pure identities must come from this extrinsic's actual
            // creation. An existing pure account can opt in through its own origin.
            if account != sponsor {
                ensure!(
                    spawner == sponsor
                        && *height == crate::System::block_number()
                        && *extrinsic_index == crate::System::extrinsic_index().unwrap_or_default()
                        && crate::Proxy::proxies(account.clone())
                            .0
                            .iter()
                            .any(|proxy| &proxy.delegate == spawner && proxy.proxy_type == decoded),
                    DispatchError::Other("InvalidProtectedProxyCreation")
                );
            }
        }
        prepare_pq_authority(account)
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn setup_benchmark_mldsa(
        account: &AccountId,
        _: &AccountId,
        _: &subtensor_hashed::mldsa::Descriptor,
    ) -> DispatchResult {
        setup_pq_registration_benchmark(account)
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn setup_benchmark_derived(
        account: &AccountId,
        _: &AccountId,
        _: &pallet_hashed_accounts::DerivedDescriptor,
    ) -> DispatchResult {
        setup_pq_registration_benchmark(account)
    }

    fn on_register(
        account: &AccountId,
        sponsor: &AccountId,
        descriptor: &subtensor_hashed::Descriptor,
    ) -> DispatchResult {
        use sp_runtime::generic::Preamble;
        let invalid = DispatchError::Other("InvalidHashedRegistrationContext");
        ensure!(account != sponsor, invalid);
        let encoded = bounded_registration_extrinsic(16 * 1024).ok_or(invalid)?;
        let mut bytes = encoded.as_slice();
        let outer = crate::UncheckedExtrinsic::decode(&mut bytes).map_err(|_| invalid)?;
        ensure!(bytes.is_empty(), invalid);
        let crate::UncheckedExtrinsic::Legacy(outer) = outer;
        let Preamble::Signed(address, _, _) = outer.0.preamble else {
            return Err(invalid);
        };
        let outer_account = match address {
            crate::Address::Raw(bytes) => AccountAuthorization::from_bytes(&bytes)
                .map_err(|_| invalid)?
                .account(),
            address => {
                <Runtime as frame_system::Config>::Lookup::lookup(address).map_err(|_| invalid)?
            }
        };
        let call = outer.0.function;
        ensure!(&outer_account == sponsor, invalid);
        let matches_registration = |call: &RuntimeCall| {
            matches!(call,
                RuntimeCall::HashedAccounts(pallet_hashed_accounts::Call::register { descriptor: subtensor_hashed::RegistrationDescriptor::Classical(descriptor) })
                if subtensor_hashed::account_id(descriptor) == *AsRef::<[u8;32]>::as_ref(account)
            )
        };
        let supported_followup = |call: &RuntimeCall| {
            matches!(
                call,
                RuntimeCall::Balances(_) | RuntimeCall::SubtensorModule(_)
            )
        };
        let deposit_guard = |call: &RuntimeCall| {
            matches!(
                call,
                RuntimeCall::HashedAccounts(
                    pallet_hashed_accounts::Call::check_registration_deposit { .. }
                )
            )
        };
        let allowed = match &call {
            RuntimeCall::HashedAccounts(_) => matches_registration(&call),
            RuntimeCall::Utility(crate::pallet_utility::Call::batch_all { calls }) => {
                match calls.as_slice() {
                    [guard, registration] if deposit_guard(guard) => {
                        matches_registration(registration)
                    }
                    [guard, registration, followup] if deposit_guard(guard) => {
                        matches_registration(registration) && supported_followup(followup)
                    }
                    [registration, followup] => {
                        matches_registration(registration) && supported_followup(followup)
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        ensure!(allowed, invalid);
        // The account record is not written yet. Check the incoming scheme so
        // registration cannot preserve a weaker preexisting hotkey owner.
        ensure!(
            pallet_subtensor::Owner::<Runtime>::try_get(account)
                .ok()
                .is_none_or(|owner| authority_satisfies_scheme(descriptor.scheme, &owner)),
            DispatchError::Other("HashedHotkeyRequiresHashedOwner")
        );
        crate::evm_origin::prepare_hashed_alias(account)?;
        crate::Proxy::remove_all_proxy_delegates(account);
        pallet_subtensor::ColdkeySwapAnnouncements::<Runtime>::remove(account);
        pallet_subtensor::ColdkeySwapDisputes::<Runtime>::remove(account);
        Ok(())
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn setup_benchmark(
        account: &AccountId,
        sponsor: &AccountId,
        descriptor: &subtensor_hashed::Descriptor,
    ) -> DispatchResult {
        use frame_support::traits::Currency;
        pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
        let _ = crate::Balances::make_free_balance_be(
            account,
            crate::TaoBalance::new(1_000_000_000_000),
        );
        setup_alias_gamma_benchmark(account);
        for index in 0..crate::MaxProxies::get() {
            let delegate = AccountId::new(sp_io::hashing::blake2_256(
                &(b"hashed-benchmark-proxy", index).encode(),
            ));
            crate::Proxy::add_proxy_delegate(account, delegate, crate::ProxyType::Any, 0)?;
        }
        let registration = RuntimeCall::HashedAccounts(pallet_hashed_accounts::Call::register {
            descriptor: (*descriptor).into(),
        });
        // Exercise decoding a near-limit first-use batch, not just the tiny
        // register call: the registration hook also inspects its outer call.
        let call = RuntimeCall::Utility(crate::pallet_utility::Call::batch_all {
            calls: alloc::vec![
                registration,
                RuntimeCall::SubtensorModule(pallet_subtensor::Call::set_weights {
                    netuid: 1.into(),
                    dests: alloc::vec![0; 4000],
                    weights: alloc::vec![0; 4000],
                    version_key: 0,
                }),
            ],
        });
        let extension = crate::TxExtension::<false>::decode(&mut &[0u8; 64][..])
            .map_err(|_| DispatchError::Other("HashedBenchmarkExtension"))?;
        let xt = crate::UncheckedExtrinsic::new_signed(
            call,
            sponsor.clone().into(),
            sp_runtime::MultiSignature::Sr25519(sp_core::sr25519::Signature::from_raw([0; 64]))
                .into(),
            extension,
        );
        // System's setter is std/test-only; benchmark setup also runs in Wasm.
        frame_support::storage::unhashed::put(
            sp_core::storage::well_known_keys::EXTRINSIC_INDEX,
            &0u32,
        );
        crate::System::note_extrinsic(xt.encode());
        Ok(())
    }
}

fn commits_sponsored_registration(
    call: &RuntimeCall,
    payer: &AccountId,
    descriptor: &pallet_hashed_accounts::DerivedDescriptor,
    depth: u8,
) -> bool {
    if depth >= 8 {
        return false;
    }
    let nested =
        |call: &RuntimeCall| commits_sponsored_registration(call, payer, descriptor, depth + 1);
    match call {
        RuntimeCall::HashedAccounts(pallet_hashed_accounts::Call::register_derived_sponsored {
            descriptor: committed,
            deposit_payer,
        }) => committed == descriptor && deposit_payer == payer,
        RuntimeCall::Utility(
            crate::pallet_utility::Call::batch { calls }
            | crate::pallet_utility::Call::batch_all { calls }
            | crate::pallet_utility::Call::force_batch { calls },
        ) => calls.iter().any(nested),
        RuntimeCall::Utility(
            crate::pallet_utility::Call::as_derivative { call, .. }
            | crate::pallet_utility::Call::as_safe_derivative { call, .. }
            | crate::pallet_utility::Call::as_protected_derivative { call, .. },
        ) => nested(call),
        RuntimeCall::Proxy(
            crate::pallet_proxy::Call::proxy { call, .. }
            | crate::pallet_proxy::Call::proxy_announced { call, .. },
        ) => nested(call),
        RuntimeCall::Multisig(
            pallet_multisig::Call::as_multi { call, .. }
            | pallet_multisig::Call::as_multi_threshold_1 { call, .. }
            | pallet_multisig::Call::as_multi_safe { call, .. }
            | pallet_multisig::Call::as_multi_threshold_1_safe { call, .. },
        ) => nested(call),
        _ => false,
    }
}

#[cfg(test)]
#[test]
fn sponsored_registration_consent_traverses_safe_wrappers_without_changing_its_commitment() {
    let payer = AccountId::new([1; 32]);
    let descriptor = pallet_hashed_accounts::DerivedDescriptor::Derivative {
        parent: payer.clone(),
        index: 7,
    };
    let inner =
        RuntimeCall::HashedAccounts(pallet_hashed_accounts::Call::register_derived_sponsored {
            descriptor: descriptor.clone(),
            deposit_payer: payer.clone(),
        });
    let wrappers = [
        RuntimeCall::Utility(crate::pallet_utility::Call::as_safe_derivative {
            index: 3,
            call: Box::new(inner.clone()),
        }),
        RuntimeCall::Multisig(pallet_multisig::Call::as_multi_safe {
            threshold: 2,
            other_signatories: alloc::vec![AccountId::new([2; 32])],
            maybe_timepoint: None,
            call: Box::new(inner.clone()),
            max_weight: Weight::zero(),
        }),
        RuntimeCall::Multisig(pallet_multisig::Call::as_multi_threshold_1_safe {
            other_signatories: alloc::vec![AccountId::new([2; 32])],
            call: Box::new(inner),
        }),
    ];
    for call in wrappers {
        assert!(commits_sponsored_registration(
            &call,
            &payer,
            &descriptor,
            0
        ));
        assert!(!commits_sponsored_registration(
            &call,
            &AccountId::new([3; 32]),
            &descriptor,
            0
        ));
        assert!(!commits_sponsored_registration(
            &call,
            &payer,
            &descriptor,
            7
        ));
    }
    let deposit = RuntimeCall::EVM(pallet_evm::Call::deposit {
        address: sp_core::H160::repeat_byte(1),
        value: None,
    });
    assert!(!commits_sponsored_registration(
        &deposit,
        &payer,
        &descriptor,
        0
    ));
}

#[cfg(test)]
#[test]
fn deposit_guarded_proxied_shield_enforces_era_cap_and_ciphertext_parse() {
    use sp_runtime::generic::Era;

    let mut valid_wire = alloc::vec![0xAB; 16];
    valid_wire.extend_from_slice(&1088u16.to_le_bytes());
    valid_wire.extend_from_slice(&[0xCC; 1088]);
    valid_wire.extend_from_slice(&[0xDD; 24]);
    valid_wire.extend_from_slice(&[0xEE; 64]);

    let wrap_deposit_guard = |inner: RuntimeCall| {
        RuntimeCall::Utility(crate::pallet_utility::Call::batch_all {
            calls: alloc::vec![
                RuntimeCall::HashedAccounts(
                    pallet_hashed_accounts::Call::check_registration_deposit {
                        max_deposit: crate::TaoBalance::new(0),
                    }
                ),
                inner,
            ],
        })
    };
    let proxied_carrier =
        |ciphertext: alloc::vec::Vec<u8>| {
            wrap_deposit_guard(RuntimeCall::Proxy(crate::pallet_proxy::Call::proxy {
                real: AccountId::new([9; 32]).into(),
                force_proxy_type: Some(crate::ProxyType::SmallTransfer),
                call: Box::new(RuntimeCall::MevShield(
                    pallet_shield::Call::submit_encrypted {
                        ciphertext: frame_support::BoundedVec::<
                            u8,
                            pallet_shield::MaxEncryptedCarrier,
                        >::truncate_from(ciphertext),
                    },
                )),
            }))
        };

    let valid_proxied = proxied_carrier(valid_wire);
    assert!(ensure_deposit_guarded_shield_valid(Era::mortal(8, 1), &valid_proxied).is_ok());
    assert_eq!(
        ensure_deposit_guarded_shield_valid(Era::Immortal, &valid_proxied),
        Err(InvalidTransaction::Stale.into())
    );
    assert_eq!(
        ensure_deposit_guarded_shield_valid(Era::mortal(16, 1), &valid_proxied),
        Err(InvalidTransaction::Stale.into())
    );

    let bad_ciphertext = proxied_carrier(alloc::vec![0u8; 5]);
    assert_eq!(
        ensure_deposit_guarded_shield_valid(Era::mortal(8, 1), &bad_ciphertext),
        Err(subtensor_runtime_common::CustomTransactionError::FailedShieldedTxParsing.into())
    );
}

fn revoke_incompatible_proxies(account: &AccountId) {
    let (proxies, _) = crate::pallet_proxy::Proxies::<Runtime>::get(account);
    for def in proxies {
        if !compatible_authority(account, &def.delegate) {
            let _ = crate::Proxy::remove_proxy_delegate(
                account,
                def.delegate.clone(),
                def.proxy_type,
                def.delay,
            );
            crate::Proxy::invalidate_announcements(account, &def.delegate);
        }
    }
}

fn revoke_all_proxies(account: &AccountId) {
    let (proxies, _) = crate::pallet_proxy::Proxies::<Runtime>::get(account);
    for def in proxies {
        crate::Proxy::invalidate_announcements(account, &def.delegate);
    }
    crate::Proxy::remove_all_proxy_delegates(account);
}

/// Alternative authorities must also use committed, rotating keys.
/// Ordinary accounts retain their existing ownership and proxy behavior.
pub(crate) fn compatible_authority(account: &AccountId, authority: &AccountId) -> bool {
    use pallet_hashed_accounts::{AuthenticationKind, SecurityFloor};
    let floor = match crate::HashedAccounts::authentication_kind(account) {
        AuthenticationKind::Ordinary | AuthenticationKind::HashedV1
            if crate::PqKeys::is_non_ecc_pq_bound(account)
                || crate::HashedAccounts::is_stateless_pq_authority(account) =>
        {
            SecurityFloor::PqRequired
        }
        AuthenticationKind::Ordinary if crate::PqKeys::is_bound(account) => {
            SecurityFloor::Committed
        }
        AuthenticationKind::Ordinary => SecurityFloor::Unrestricted,
        AuthenticationKind::HashedV1 => SecurityFloor::Committed,
        AuthenticationKind::MlDsa | AuthenticationKind::DerivedPq => SecurityFloor::PqRequired,
    };
    crate::HashedAccounts::authority_meets(authority, floor)
}

fn authority_satisfies_scheme(_: subtensor_hashed::Scheme, authority: &AccountId) -> bool {
    crate::HashedAccounts::authority_meets(
        authority,
        pallet_hashed_accounts::SecurityFloor::Committed,
    )
}

/// PQ accounts may grant and execute classical proxy delegates.
/// Sudo dispatch, sudo-override classification, fee sponsorship, and freeze
/// checks for incompatible delegates still use `compatible_authority`.
pub struct HashedProxyPolicy;
impl frame_support::traits::Contains<(AccountId, AccountId)> for HashedProxyPolicy {
    fn contains((_real, _delegate): &(AccountId, AccountId)) -> bool {
        true
    }
}
impl crate::pallet_proxy::ProxyAccountPolicy<AccountId> for HashedProxyPolicy {
    fn allows_proxied_call<C: 'static>(real: &AccountId, delegate: &AccountId, call: &C) -> bool {
        let Some(call) = (call as &dyn core::any::Any).downcast_ref::<RuntimeCall>() else {
            return true;
        };
        if compatible_authority(real, delegate) {
            return true;
        }
        if pallet_sudo::Key::<Runtime>::get().as_ref() == Some(real)
            && matches!(call, RuntimeCall::Sudo(_))
        {
            return false;
        }
        if pallet_pq_keys::EcFrozen::<Runtime>::get()
            && !<crate::proxy_filters::FrozenEcAllowedCalls as frame_support::traits::Contains<
                RuntimeCall,
            >>::contains(call)
        {
            return false;
        }
        true
    }
    fn allows_fee_sponsorship(real: &AccountId, delegate: &AccountId) -> bool {
        compatible_authority(real, delegate)
    }
    fn allows_announced_execution(real: &AccountId, delegate: &AccountId) -> bool {
        if !pallet_pq_keys::EcFrozen::<Runtime>::get() {
            return true;
        }
        compatible_authority(real, delegate)
            && account_active_during_freeze(real)
            && account_active_during_freeze(delegate)
    }
    fn requires_protection(account: &AccountId) -> bool {
        crate::HashedAccounts::requires_pq_derived_protection(account)
    }
    fn can_create_protected(account: &AccountId) -> bool {
        crate::HashedAccounts::is_known_pq_parent(account)
    }
    fn on_create_protected_pure(
        pure: &AccountId,
        spawner: &AccountId,
        proxy_type_encoded: &[u8],
        index: u16,
        height_encoded: &[u8],
        extrinsic_index: u32,
    ) -> DispatchResult {
        let mut height_input = height_encoded;
        let height = u32::decode(&mut height_input)
            .map_err(|_| DispatchError::Other("InvalidProtectedProxyHeight"))?;
        ensure!(
            height_input.is_empty(),
            DispatchError::Other("InvalidProtectedProxyHeight")
        );
        let descriptor = pallet_hashed_accounts::DerivedDescriptor::PureProxy {
            spawner: spawner.clone(),
            proxy_type: proxy_type_encoded
                .to_vec()
                .try_into()
                .map_err(|_| DispatchError::Other("InvalidProtectedProxyType"))?,
            index,
            height,
            extrinsic_index,
        };
        ensure!(
            &descriptor.account_id() == pure,
            DispatchError::Other("InvalidProtectedProxyAccount")
        );
        crate::HashedAccounts::register_derived_with_sponsor(spawner, descriptor)
    }
    /// The benchmark creates the pure proxy with the default type at index 0.
    #[cfg(feature = "runtime-benchmarks")]
    fn setup_protected_benchmark(account: &AccountId) -> Result<AccountId, DispatchError> {
        let spawner = setup_pq_benchmark_graph(account)?;
        // The pure account depends on the block, which FRAME moves from 0 to 1 before the call.
        if crate::System::block_number() == 0 {
            crate::System::set_block_number(1);
        }
        let pure = crate::Proxy::pure_account(&spawner, &crate::ProxyType::default(), 0, None)?;
        setup_alias_gamma_benchmark(&pure);
        Ok(spawner)
    }
    fn weight() -> Weight {
        pallet_subtensor::staking::fee_preserving_additional_work(
            <Runtime as frame_system::Config>::DbWeight::get().reads(10),
        )
    }
    fn grant_weight() -> Weight {
        use crate::pallet_proxy::WeightInfo;
        pallet_subtensor::staking::fee_preserving_additional_work(
            <Runtime as frame_system::Config>::DbWeight::get()
                .reads(11)
                .saturating_add(
                    <Runtime as crate::pallet_proxy::Config>::WeightInfo::reject_announcement(
                        crate::MaxPending::get(),
                        crate::MaxProxies::get(),
                    ),
                ),
        )
    }
    fn on_grant(real: &AccountId, delegate: &AccountId) {
        if crate::HashedAccounts::is_protected(real)
            || crate::HashedAccounts::is_stateless_pq_authority(real)
            || crate::PqKeys::is_bound(real)
        {
            crate::Proxy::invalidate_announcements(real, delegate);
        }
    }
}

/// Revoke classical multisig dispatch once the multisig account itself has
/// acquired a direct PQ/rotating key binding or governance recovery.
pub struct HashedMultisigPolicy;
impl pallet_multisig::MultisigAccountPolicy<AccountId> for HashedMultisigPolicy {
    fn allows_multisig_dispatch(multisig: &AccountId) -> bool {
        !crate::PqKeys::is_bound(multisig) && !crate::PqKeys::is_migrated(multisig)
    }
}

/// Utility descendants keep the parent's immutable PQ security floor.
pub struct HashedDerivedPolicy;
impl crate::pallet_utility::DerivedAccountPolicy<AccountId> for HashedDerivedPolicy {
    fn requires_protection(account: &AccountId) -> bool {
        crate::HashedAccounts::requires_pq_derived_protection(account)
    }
    fn allows_derived_dispatch(derived: &AccountId) -> bool {
        !crate::PqKeys::is_bound(derived) && !crate::PqKeys::is_migrated(derived)
    }
    fn can_create_protected(account: &AccountId) -> bool {
        crate::HashedAccounts::is_known_pq_parent(account)
    }
    fn weight() -> Weight {
        pallet_subtensor::staking::fee_preserving_additional_work(
            crate::HashedAccounts::protected_query_weight(),
        )
    }
    fn on_protected_derivative(
        parent: &AccountId,
        child: &AccountId,
        index: u16,
    ) -> DispatchResult {
        let descriptor = pallet_hashed_accounts::DerivedDescriptor::Derivative {
            parent: parent.clone(),
            index,
        };
        frame_support::ensure!(
            &descriptor.account_id() == child,
            frame_support::pallet_prelude::DispatchError::Other("InvalidProtectedDerivative")
        );
        if let Some(record) = pallet_hashed_accounts::DerivedAuthorities::<Runtime>::get(child) {
            frame_support::ensure!(
                record.descriptor == descriptor,
                pallet_hashed_accounts::Error::<Runtime>::DescriptorMismatch
            );
            return Ok(());
        }
        let mode = if is_current_full_sudo_override() {
            SudoOverrideMode::Full
        } else {
            SudoOverrideMode::None
        };
        crate::HashedAccounts::register_derived_with_authorization_with_mode(
            parent, parent, descriptor, mode,
        )
    }
    /// The benchmark uses the derivative at index 0.
    #[cfg(feature = "runtime-benchmarks")]
    fn setup_protected_benchmark(parent: &AccountId) -> Result<AccountId, DispatchError> {
        let parent = setup_pq_benchmark_graph(parent)?;
        let child = pallet_hashed_accounts::DerivedDescriptor::Derivative {
            parent: parent.clone(),
            index: 0,
        };
        setup_alias_gamma_benchmark(&child.account_id());
        Ok(parent)
    }
}

/// A valid depth-15, 1023-node parent makes a new child reach both protocol
/// bounds. Every cached record is derived from an already established PQ leaf.
#[cfg(feature = "runtime-benchmarks")]
fn setup_pq_benchmark_graph(marker: &AccountId) -> Result<AccountId, DispatchError> {
    use frame_support::traits::Currency;
    use pallet_hashed_accounts::{DerivedAuthorities, DerivedAuthorityRecord, DerivedDescriptor};
    pallet_admin_utils::HashedAccountsEnabled::<Runtime>::put(true);
    let mut members = Vec::new();
    for member in 0u16..100 {
        let seed = sp_io::hashing::blake2_256(&(b"pq/benchmark/leaf", marker, member).encode());
        let public =
            subtensor_hashed::mldsa::public_key_from_seed(&seed).map_err(DispatchError::Other)?;
        let descriptor = subtensor_hashed::mldsa::Descriptor {
            version: 2,
            algorithm: 4,
            initial_commitment: subtensor_hashed::mldsa::commitment(&public),
        };
        let leaf = AccountId::new(subtensor_hashed::mldsa::account_id(&descriptor));
        pallet_hashed_accounts::MlDsaAccounts::<Runtime>::insert(
            &leaf,
            pallet_hashed_accounts::MlDsaAccountRecord {
                descriptor,
                generation: 0,
                commitment: descriptor.initial_commitment,
            },
        );
        let mut parent = leaf;
        let length = if member == 99 {
            14u8
        } else if member < 17 {
            10
        } else {
            9
        };
        for depth in 1u8..=length {
            let child = DerivedDescriptor::Derivative {
                parent: parent.clone(),
                index: member.saturating_mul(16).saturating_add(u16::from(depth)),
            };
            let account = child.account_id();
            let dependencies = alloc::vec![parent]
                .try_into()
                .map_err(|_| DispatchError::Other("BenchmarkProofBound"))?;
            DerivedAuthorities::<Runtime>::insert(
                &account,
                DerivedAuthorityRecord {
                    descriptor: child,
                    pq_dependencies: dependencies,
                    depth,
                    nodes: u32::from(depth).saturating_add(1),
                },
            );
            pallet_hashed_accounts::VerifiedDerivedPq::<Runtime>::insert(&account, ());
            parent = account;
        }
        members.push(parent);
    }
    members.sort();
    let members: pallet_hashed_accounts::DerivedSignatories = members
        .try_into()
        .map_err(|_| DispatchError::Other("BenchmarkMembersBound"))?;
    let descriptor = DerivedDescriptor::Multisig {
        threshold: 100,
        signatories: members.clone(),
    };
    let parent = descriptor.account_id();
    DerivedAuthorities::<Runtime>::insert(
        &parent,
        DerivedAuthorityRecord {
            descriptor,
            pq_dependencies: members,
            depth: 15,
            nodes: 1023,
        },
    );
    pallet_hashed_accounts::VerifiedDerivedPq::<Runtime>::insert(&parent, ());
    let _ = crate::Balances::make_free_balance_be(
        &parent,
        crate::TaoBalance::new(1_000_000_000_000_000),
    );
    Ok(parent)
}

/// Maximum valid alternate-authority scans and the nonempty alias sweep. The
/// announcements intentionally target another real account; target-specific
/// pending approvals would correctly make registration fail instead.
#[cfg(feature = "runtime-benchmarks")]
fn setup_pq_registration_benchmark(account: &AccountId) -> DispatchResult {
    use frame_support::traits::Currency;
    use pallet_hashed_accounts::{DerivedAuthorities, DerivedDescriptor};
    let owner = setup_pq_benchmark_graph(account)?;
    pallet_subtensor::Owner::<Runtime>::insert(account, &owner);
    let _ = crate::Balances::make_free_balance_be(
        account,
        crate::TaoBalance::new(1_000_000_000_000_000),
    );
    let template = DerivedAuthorities::<Runtime>::get(&owner)
        .ok_or(DispatchError::Other("BenchmarkGraphMissing"))?;
    for index in 0..crate::MaxProxies::get() {
        let mut record = template.clone();
        if let DerivedDescriptor::Multisig { threshold, .. } = &mut record.descriptor {
            *threshold = u16::try_from(index.saturating_add(1))
                .map_err(|_| DispatchError::Other("BenchmarkProxyBound"))?;
        }
        let delegate = record.descriptor.account_id();
        DerivedAuthorities::<Runtime>::insert(&delegate, record);
        pallet_hashed_accounts::VerifiedDerivedPq::<Runtime>::insert(&delegate, ());
        let _ = crate::Balances::make_free_balance_be(
            &delegate,
            crate::TaoBalance::new(1_000_000_000_000_000),
        );
        crate::Proxy::add_proxy_delegate(account, delegate.clone(), crate::ProxyType::Any, 1)?;
        let unrelated = AccountId::new(sp_io::hashing::blake2_256(
            &(b"pq/benchmark/announcement", account, index).encode(),
        ));
        let _ = crate::Balances::make_free_balance_be(
            &unrelated,
            crate::TaoBalance::new(1_000_000_000_000_000),
        );
        crate::Proxy::add_proxy_delegate(&unrelated, delegate.clone(), crate::ProxyType::Any, 1)?;
        for pending in 0..crate::MaxPending::get() {
            let hash = sp_core::H256::from(sp_io::hashing::blake2_256(&(index, pending).encode()));
            crate::Proxy::announce(
                RuntimeOrigin::signed(delegate.clone()),
                unrelated.clone().into(),
                hash,
            )?;
        }
    }
    let backing = setup_alias_gamma_benchmark(account);
    let _ = crate::Balances::make_free_balance_be(&backing, crate::TaoBalance::new(1_000_000_000));
    Ok(())
}

/// Registration probes every subnet for a gamma deposit at the account's old
/// alias backing account and moves its gamma balance on each: root and as many
/// more as `SubnetLimit` admits.
#[cfg(feature = "runtime-benchmarks")]
fn setup_alias_gamma_benchmark(account: &AccountId) -> AccountId {
    use pallet_evm::AddressMapping;
    let alias = sp_core::H160::from(crate::HashedAccounts::evm_alias(account));
    let backing =
        pallet_evm::HashedAddressMapping::<sp_runtime::traits::BlakeTwo256>::into_account_id(alias);
    for netuid in 0..=pallet_subtensor::SubnetLimit::<Runtime>::get() {
        let netuid = subtensor_runtime_common::NetUid::from(netuid);
        pallet_subtensor::NetworksAdded::<Runtime>::insert(netuid, true);
        pallet_subtensor::GammaBalances::<Runtime>::insert(
            netuid,
            &backing,
            subtensor_runtime_common::GammaBalance::from(1),
        );
    }
    backing
}
