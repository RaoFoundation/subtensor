mod call_groups;

use alloc::{format, vec::Vec};

use call_groups::*;
use frame_support::traits::{Contains, InstanceFilter};
use subtensor_runtime_common::{
    CallFilterMetadata, FilterMode, ProxyFilterInfo, ProxyType, ProxyTypeInfo,
};

use crate::RuntimeCall;

// ============================================================================
// Per-proxy allow-lists
//
// Each proxy type's permission set is an *additive* union of whole call groups
// from `call_groups`. A call a proxy does not list is denied. `Any` allows
// everything except permanent PQ binding calls; the deprecated proxies allow nothing.
//
// `Contains` for a tuple is logical OR (any member matches), so these aliases
// read as "allow if the call is in any of these groups".
// ============================================================================

/// Admin-utils configuration granted to broad proxies. Root-only
/// (`RootConfigCalls`) calls are still inert (they need `ensure_root`).
/// Owner-key rotation is **not** inert: `sudo_set_sn_owner_hotkey` is
/// owner-or-root, so `OwnerKeyCalls` stays inventory-only.
type AdminAll = (SubnetManagementCalls, RootConfigCalls);

/// `Transfer`: liquid value movement.
type TransferAllowed = (BalanceTransferCalls, StakeTransferCalls, GammaTransferCalls);

/// `Staking`: stake position management and accumulated root-dividend claims.
type StakingAllowed = (StakeManagementCalls, RootClaimCalls);

/// `Lock`: stake conviction-lock management and nothing else.
type LockAllowed = LockCalls;

/// `Registration`: acquire a slot (POW or by burn).
type RegistrationAllowed = (PowRegistrationCalls, BurnedRegistrationCalls);

/// `Owner`: run a subnet you own — subnet identity (including bounded,
/// netuid-scoped `SubtensorModule::subnet_owner_remark`) and the owner-settable
/// admin config. Excludes `System::remark` / `System::remark_with_event`,
/// root-only admin (it can't pass `ensure_root`), owner-key rotation, and
/// privileged `System` calls.
type OwnerAllowed = (SubnetIdentityCalls, SubnetManagementCalls);

/// `SubnetLeaseBeneficiary`: operate a leased subnet (activation, identity, the
/// owner-settable subnet management config, and the subnet's service).
type SubnetLeaseAllowed = (
    SubnetActivationCalls,
    SubnetIdentityCalls,
    SubnetManagementCalls,
    ServiceCalls,
);

/// `Weights`: submit weights for the real hotkey and nothing else. The
/// least-privilege grant for a third-party weight setter: it cannot re-point
/// the axon or the EVM key, so it cannot redirect where the subnet reaches or
/// pays the neuron.
type WeightsAllowed = WeightCalls;

/// `Validate`: run a validator hotkey from an operations key. Weights, axon /
/// prometheus serving, EVM-key association, and commitments. No stake, no
/// transfers, no key rotation, no child keys, no take changes, no wrappers
/// (`Utility`, `Proxy`, `Multisig`), so the delegate can never move or lock the
/// real's TAO or alpha. Carries forward `ProxyType::Validate` from PR #2543
/// (ppolewicz) and PR #3041 (cisterciansis), re-indexed after `BasketTrading`.
type ValidateAllowed = (WeightCalls, NeuronServingCalls, CommitmentCalls);

/// `NonTransfer`: excludes liquid value movement, coldkey swaps, sudo, EVM,
/// Contracts, and Crowdloan calls that can move value indirectly, Multisig
/// wrappers (they re-dispatch on a fresh origin that drops this filter),
/// `MevShield::store_encrypted` (decrypt-and-dispatch drops the filter),
/// owner-key rotation, deferred order approvals, protected-account creation,
/// crediting gamma to a coldkey's balance or deposit, lifting a gamma
/// deposit's daily spend cap, or listing a service, basket trading (which
/// needs the explicit `BasketTrading` grant), lending positions (which need
/// the explicit `Lending` grant) and gamma spending (only `Any`).
/// Sudo is excluded because a sudo-key principal would otherwise hand the
/// delegate root, including forced transfers.
/// `SudoCalls` and `TaoUsdPriceFeedCalls` are inventory-only: no restricted
/// proxy grants them.
///
/// During `EcFrozen`, classical signers may use these groups except for
/// `terminate_lease`, which `FrozenEcAllowedCalls` rejects before this check.
/// Fund-neutral calls remain available: weight setting, subnet owner and
/// root hyperparameters, serving, child keys, takes, identity, deposit-free
/// commitments and POW registration. Utility batches and `Proxy::proxy` are
/// allowed only when every inner call is; every other wrapper (Multisig, Sudo,
/// Scheduler, `dispatch_as`, MEV Shield) stays frozen.
type FrozenEcInnerAllowed = (
    WeightCalls,
    AdminAll,
    SubnetIdentityCalls,
    SubnetActivationCalls,
    ChildKeyCalls,
    NeuronServingCalls,
    SubtensorCommonCalls,
    PowRegistrationCalls,
    CommitmentCalls,
);

/// Bound on wrapper nesting the freeze filter will look through.
const FROZEN_EC_MAX_DEPTH: u32 = 4;

pub struct FrozenEcAllowedCalls;

impl FrozenEcAllowedCalls {
    fn allowed(call: &RuntimeCall, depth: u32) -> bool {
        use pallet_subtensor::Call as SubtensorCall;
        use pallet_subtensor_proxy::Call as ProxyCall;
        use pallet_subtensor_utility::Call as UtilityCall;
        if depth > FROZEN_EC_MAX_DEPTH {
            return false;
        }
        match call {
            RuntimeCall::Utility(UtilityCall::batch { calls })
            | RuntimeCall::Utility(UtilityCall::batch_all { calls })
            | RuntimeCall::Utility(UtilityCall::force_batch { calls }) => {
                calls.iter().all(|inner| Self::allowed(inner, depth + 1))
            }
            RuntimeCall::Proxy(ProxyCall::proxy { call, .. }) => Self::allowed(call, depth + 1),
            // Termination settles dividends and transfers subnet ownership and residual stake.
            RuntimeCall::SubtensorModule(SubtensorCall::terminate_lease { .. }) => false,
            other => FrozenEcInnerAllowed::contains(other),
        }
    }
}

impl Contains<RuntimeCall> for FrozenEcAllowedCalls {
    fn contains(call: &RuntimeCall) -> bool {
        Self::allowed(call, 0)
    }
}

type NonTransferAllowed = (
    InfraCommonCalls,
    AdminAll,
    StakeManagementCalls,
    PowRegistrationCalls,
    BurnedRegistrationCalls,
    FaucetCalls,
    RootRegistrationCalls,
    HotkeySwapCalls,
    CriticalNetworkCalls,
    ChildKeyCalls,
    RootClaimCalls,
    SubnetIdentityCalls,
    SubnetActivationCalls,
    LockCalls,
    StakeAndLockCalls,
    SubtensorValueCalls,
    WeightCalls,
    NeuronServingCalls,
    SubtensorCommonCalls,
);

/// `NonFungible`: nothing that moves, locks, burns or spends TAO/alpha, no key
/// swaps, no sudo, no Multisig wrappers (fresh-origin re-dispatch), no
/// `store_encrypted`, deferred order approvals, protected-account creation, and no owner-key rotation.
type NonFungibleAllowed = (
    InfraCommonCalls,
    AdminAll,
    PowRegistrationCalls,
    FaucetCalls,
    CriticalNetworkCalls,
    ChildKeyCalls,
    RootClaimCalls,
    SubnetIdentityCalls,
    SubnetActivationCalls,
    WeightCalls,
    NeuronServingCalls,
    SubtensorCommonCalls,
);

/// `NonCritical`: day-to-day operations including value movement, but no sudo,
/// network dissolution, root/burned registration, coldkey swaps, Crowdloan
/// wrappers (they re-dispatch a caller-supplied call as the real coldkey),
/// Multisig wrappers, `store_encrypted`, owner-key rotation, deferred order approvals,
/// protected-account creation, basket trading (which needs the explicit
/// `BasketTrading` grant), lending positions (which need the explicit
/// `Lending` grant) or gamma spending (only `Any`). EVM execution can
/// reconstruct an unrestricted native origin through precompiles, so it requires
/// full authority even when the requested target is an ordinary contract.
type NonCriticalAllowed = (
    InfraCommonCalls,
    ContractsCalls,
    AdminAll,
    BalanceTransferCalls,
    BalanceMaintenanceCalls,
    StakeManagementCalls,
    StakeTransferCalls,
    PowRegistrationCalls,
    FaucetCalls,
    HotkeySwapCalls,
    ChildKeyCalls,
    RootClaimCalls,
    SubnetIdentityCalls,
    SubnetActivationCalls,
    LockCalls,
    StakeAndLockCalls,
    SubtensorValueCalls,
    WeightCalls,
    NeuronServingCalls,
    GammaCreditCalls,
    GammaTransferCalls,
    GammaDepositAuthorityCalls,
    ServiceCalls,
    SubtensorCommonCalls,
);

fn supports_recipient_guards(proxy_type: &ProxyType) -> bool {
    // Hotkey-operation grants cannot move funds and deliberately exclude wrappers.
    !proxy_type.is_deprecated() && !matches!(proxy_type, ProxyType::Validate | ProxyType::Weights)
}

/// Calls added to every proxy type that `supports_recipient_guards`: the recipient
/// guards, and the shield carrier so a delegate can submit a shielded transaction
/// for the real (`Proxy::proxy(real, submit_encrypted)`). Neither spends the real's
/// funds beyond the fee, which `RealPaysFee` already governs.
type UniversalGrantCalls = (RecipientGuardCalls, MevShieldSubmitCalls);

pub(crate) fn proxy_type_filter(proxy_type: &ProxyType, call: &RuntimeCall) -> bool {
    if ProxyDeniedPqBindCalls::contains(call) {
        return false;
    }
    if supports_recipient_guards(proxy_type) && UniversalGrantCalls::contains(call) {
        return true;
    }
    match proxy_type {
        ProxyType::Any => true,
        ProxyType::Owner => OwnerAllowed::contains(call),
        ProxyType::NonCritical => NonCriticalAllowed::contains(call),
        ProxyType::NonTransfer => NonTransferAllowed::contains(call),
        ProxyType::NonFungible => NonFungibleAllowed::contains(call),
        ProxyType::Staking => StakingAllowed::contains(call),
        ProxyType::Registration => RegistrationAllowed::contains(call),
        ProxyType::Transfer => TransferAllowed::contains(call),
        ProxyType::SmallTransfer => SmallTransferCalls::contains(call),
        ProxyType::ChildKeys => ChildKeyCalls::contains(call),
        ProxyType::SwapHotkey => HotkeySwapCalls::contains(call),
        ProxyType::SubnetLeaseBeneficiary => SubnetLeaseAllowed::contains(call),
        ProxyType::RootClaim => RootClaimCalls::contains(call),
        ProxyType::BasketTrading => BasketTradingCalls::contains(call),
        ProxyType::Validate => ValidateAllowed::contains(call),
        ProxyType::Weights => WeightsAllowed::contains(call),
        ProxyType::Lock => LockAllowed::contains(call),
        ProxyType::Lending => LendingCalls::contains(call),
        ProxyType::SudoUncheckedSetCode => SudoSetCodeCalls::contains(call),
        ProxyType::Triumvirate
        | ProxyType::Senate
        | ProxyType::Governance
        | ProxyType::RootWeights
        | ProxyType::GammaSpend => false,
    }
}

impl InstanceFilter<RuntimeCall> for ProxyType {
    fn filter(&self, call: &RuntimeCall) -> bool {
        proxy_type_filter(self, call)
    }

    fn is_superset(&self, other: &Self) -> bool {
        match (self, other) {
            (x, y) if x == y => true,
            (ProxyType::Any, _) => true,
            (_, ProxyType::Any) => false,
            // Keep this positive list explicit. A future proxy type that can
            // move value must not become addable through `NonTransfer` by
            // default. `SudoUncheckedSetCode` is not listed: `NonTransfer`
            // no longer reaches Sudo. `SubnetLeaseBeneficiary` is not listed: it
            // lists the subnet's service.
            (
                ProxyType::NonTransfer,
                ProxyType::Owner
                | ProxyType::Senate
                | ProxyType::NonFungible
                | ProxyType::Triumvirate
                | ProxyType::Governance
                | ProxyType::Staking
                | ProxyType::Registration
                | ProxyType::RootWeights
                | ProxyType::ChildKeys
                | ProxyType::SwapHotkey
                | ProxyType::RootClaim
                | ProxyType::Validate
                | ProxyType::Weights
                | ProxyType::Lock,
            ) => true,
            (ProxyType::Transfer, ProxyType::SmallTransfer) => true,
            (ProxyType::Staking, ProxyType::RootClaim) => true,
            (ProxyType::Validate, ProxyType::Weights) => true,
            _ => false,
        }
    }
}

// ============================================================================
// Runtime API metadata
//
// The client-facing allowlist view is derived from the same call groups the
// filter uses, so the two cannot drift.
// ============================================================================

/// The filter mode (allow-all or an explicit allowlist) for one proxy type.
fn proxy_filter_mode(proxy_type: ProxyType) -> FilterMode {
    let mut mode = match proxy_type {
        ProxyType::Any => FilterMode::Allow(AllCalls::call_infos()),
        ProxyType::Owner => FilterMode::Allow(OwnerAllowed::call_infos()),
        ProxyType::NonCritical => FilterMode::Allow(NonCriticalAllowed::call_infos()),
        ProxyType::NonTransfer => FilterMode::Allow(NonTransferAllowed::call_infos()),
        ProxyType::NonFungible => FilterMode::Allow(NonFungibleAllowed::call_infos()),
        ProxyType::Staking => FilterMode::Allow(StakingAllowed::call_infos()),
        ProxyType::Registration => FilterMode::Allow(RegistrationAllowed::call_infos()),
        ProxyType::Transfer => FilterMode::Allow(TransferAllowed::call_infos()),
        ProxyType::SmallTransfer => FilterMode::Allow(SmallTransferCalls::call_infos()),
        ProxyType::ChildKeys => FilterMode::Allow(ChildKeyCalls::call_infos()),
        ProxyType::SwapHotkey => FilterMode::Allow(HotkeySwapCalls::call_infos()),
        ProxyType::SubnetLeaseBeneficiary => FilterMode::Allow(SubnetLeaseAllowed::call_infos()),
        ProxyType::RootClaim => FilterMode::Allow(RootClaimCalls::call_infos()),
        ProxyType::BasketTrading => FilterMode::Allow(BasketTradingCalls::call_infos()),
        ProxyType::Validate => FilterMode::Allow(ValidateAllowed::call_infos()),
        ProxyType::Weights => FilterMode::Allow(WeightsAllowed::call_infos()),
        ProxyType::Lock => FilterMode::Allow(LockAllowed::call_infos()),
        ProxyType::Lending => FilterMode::Allow(LendingCalls::call_infos()),
        ProxyType::SudoUncheckedSetCode => FilterMode::Allow(SudoSetCodeCalls::call_infos()),
        ProxyType::Triumvirate
        | ProxyType::Senate
        | ProxyType::Governance
        | ProxyType::RootWeights
        | ProxyType::GammaSpend => FilterMode::Allow(Vec::new()),
    };
    if supports_recipient_guards(&proxy_type)
        && let FilterMode::Allow(ref mut calls) = mode
    {
        for call in UniversalGrantCalls::call_infos() {
            if !calls.contains(&call) {
                calls.push(call);
            }
        }
    }
    let denied = ProxyDeniedPqBindCalls::call_infos();
    if let FilterMode::Allow(ref mut calls) = mode {
        calls.retain(|call| !denied.contains(call));
    }
    mode
}

/// Crowdloan finalization must not store or dispatch permanent PQ binding calls
/// (including nested inside wrappers), preventing an EVM caller from half-binding
/// its mapped backing account without writing H160 bindings (#37).
pub fn crowdloan_finalization_call_allowed(call: &RuntimeCall) -> bool {
    crowdloan_finalization_call_allowed_depth(call, 0)
}

fn crowdloan_finalization_call_allowed_depth(call: &RuntimeCall, depth: u8) -> bool {
    if depth >= 8 || ProxyDeniedPqBindCalls::contains(call) {
        return false;
    }
    match call {
        RuntimeCall::Utility(
            pallet_subtensor_utility::Call::batch { calls }
            | pallet_subtensor_utility::Call::batch_all { calls }
            | pallet_subtensor_utility::Call::force_batch { calls },
        ) => calls
            .iter()
            .all(|inner| crowdloan_finalization_call_allowed_depth(inner, depth.saturating_add(1))),
        RuntimeCall::Utility(
            pallet_subtensor_utility::Call::as_derivative { call, .. }
            | pallet_subtensor_utility::Call::as_safe_derivative { call, .. }
            | pallet_subtensor_utility::Call::as_protected_derivative { call, .. }
            | pallet_subtensor_utility::Call::with_weight { call, .. }
            | pallet_subtensor_utility::Call::dispatch_as { call, .. }
            | pallet_subtensor_utility::Call::dispatch_as_fallible { call, .. },
        ) => crowdloan_finalization_call_allowed_depth(call, depth.saturating_add(1)),
        RuntimeCall::Utility(pallet_subtensor_utility::Call::if_else { main, fallback }) => {
            crowdloan_finalization_call_allowed_depth(main, depth.saturating_add(1))
                && crowdloan_finalization_call_allowed_depth(fallback, depth.saturating_add(1))
        }
        RuntimeCall::Proxy(
            pallet_subtensor_proxy::Call::proxy { call, .. }
            | pallet_subtensor_proxy::Call::proxy_announced { call, .. },
        ) => crowdloan_finalization_call_allowed_depth(call, depth.saturating_add(1)),
        RuntimeCall::Multisig(
            pallet_multisig::Call::as_multi { call, .. }
            | pallet_multisig::Call::as_multi_threshold_1 { call, .. }
            | pallet_multisig::Call::as_multi_safe { call, .. }
            | pallet_multisig::Call::as_multi_threshold_1_safe { call, .. },
        ) => crowdloan_finalization_call_allowed_depth(call, depth.saturating_add(1)),
        RuntimeCall::Sudo(
            pallet_sudo::Call::sudo { call }
            | pallet_sudo::Call::sudo_unchecked_weight { call, .. }
            | pallet_sudo::Call::sudo_as { call, .. },
        ) => crowdloan_finalization_call_allowed_depth(call, depth.saturating_add(1)),
        RuntimeCall::Crowdloan(pallet_crowdloan::Call::create {
            call: Some(inner), ..
        }) => crowdloan_finalization_call_allowed_depth(inner, depth.saturating_add(1)),
        _ => true,
    }
}

/// Every proxy type with its on-chain index and deprecation flag.
pub fn get_all_proxy_type_infos() -> Vec<ProxyTypeInfo> {
    (0u8..=u8::MAX)
        .filter_map(|index| {
            ProxyType::try_from(index)
                .ok()
                .map(|proxy_type| ProxyTypeInfo {
                    name: format!("{:?}", proxy_type).into_bytes(),
                    index,
                    deprecated: proxy_type.is_deprecated(),
                })
        })
        .collect()
}

/// Filter metadata for the requested proxy types (all of them when `None`).
pub fn get_proxy_filters(proxy_types: Option<Vec<u8>>) -> Vec<ProxyFilterInfo> {
    (0u8..=u8::MAX)
        .filter_map(|index| {
            ProxyType::try_from(index)
                .ok()
                .map(|proxy_type| (index, proxy_type))
        })
        .filter(|(index, _)| {
            proxy_types
                .as_ref()
                .is_none_or(|selected| selected.contains(index))
        })
        .map(|(index, proxy_type)| ProxyFilterInfo {
            proxy_type: index,
            name: format!("{:?}", proxy_type).into_bytes(),
            deprecated: proxy_type.is_deprecated(),
            filter_mode: proxy_filter_mode(proxy_type),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use alloc::{
        collections::BTreeSet,
        string::{String, ToString},
        vec,
    };
    use frame_support::traits::GetCallMetadata;
    use subtensor_runtime_common::CallInfo;

    fn call_name(info: &CallInfo) -> String {
        format!(
            "{}::{}",
            String::from_utf8_lossy(&info.pallet_name),
            String::from_utf8_lossy(&info.call_name)
        )
    }

    /// All `pallet::call` names in the runtime, straight from `RuntimeCall`
    /// metadata.
    fn all_runtime_calls() -> BTreeSet<String> {
        RuntimeCall::get_module_names()
            .iter()
            .flat_map(|module| {
                RuntimeCall::get_call_names(module)
                    .iter()
                    .map(move |call| format!("{}::{}", module, call))
            })
            .collect()
    }

    fn group_calls<G: CallFilterMetadata>() -> BTreeSet<String> {
        G::call_infos().iter().map(call_name).collect()
    }

    /// The set of calls a proxy type allows, taken from its metadata view.
    fn allowed_calls(proxy_type: ProxyType) -> BTreeSet<String> {
        match proxy_filter_mode(proxy_type) {
            FilterMode::AllowAll => all_runtime_calls(),
            FilterMode::Allow(infos) => infos.iter().map(call_name).collect(),
        }
    }

    fn expected_calls(calls: &[&str]) -> BTreeSet<String> {
        calls.iter().copied().map(str::to_string).collect()
    }

    fn expected(calls: &[&str]) -> BTreeSet<String> {
        calls
            .iter()
            .copied()
            .chain([
                "HashedAccounts::check_registration_deposit",
                "HashedAccounts::check_registered",
                "HashedAccounts::check_derived",
                "Utility::batch_all",
                "MevShield::submit_encrypted",
            ])
            .map(str::to_string)
            .collect()
    }

    fn all_proxy_types() -> Vec<ProxyType> {
        (0u8..=u8::MAX)
            .filter_map(|index| ProxyType::try_from(index).ok())
            .collect()
    }

    /// Every proxy type that admits the recipient guards can carry a shielded
    /// transaction for its real (`Proxy::proxy(real, submit_encrypted)`), so the
    /// real's `RealPaysFee` opt-in can cover the carrier fee. The hotkey grants and
    /// deprecated types cannot, and `store_encrypted` stays reachable only by `Any`.
    #[test]
    fn shield_carrier_is_granted_to_every_guarded_proxy_type() {
        use frame_support::pallet_prelude::BoundedVec;

        let submit = RuntimeCall::MevShield(pallet_shield::Call::submit_encrypted {
            ciphertext: BoundedVec::truncate_from(vec![0xAA; 64]),
        });
        let store = RuntimeCall::MevShield(pallet_shield::Call::store_encrypted {
            encrypted_call: BoundedVec::truncate_from(vec![0xAA; 64]),
        });
        for proxy_type in all_proxy_types() {
            let granted = supports_recipient_guards(&proxy_type);
            assert_eq!(
                proxy_type.filter(&submit),
                granted,
                "{proxy_type:?} submit_encrypted"
            );
            assert_eq!(
                allowed_calls(proxy_type).contains("MevShield::submit_encrypted"),
                granted,
                "{proxy_type:?} advertised submit_encrypted"
            );
            assert_eq!(
                proxy_type.filter(&store),
                proxy_type == ProxyType::Any,
                "{proxy_type:?} store_encrypted"
            );
        }
        assert!(!ProxyType::Validate.filter(&submit));
        assert!(!ProxyType::Weights.filter(&submit));
        assert!(ProxyType::SmallTransfer.filter(&submit));
        assert!(ProxyType::Staking.filter(&submit));
    }

    #[test]
    fn migrated_h160_association_requires_full_proxy_authority() {
        let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::associate_pq_evm_key {
            netuid: 1.into(),
            hotkey: crate::AccountId::new([1; 32]),
            evm_key: sp_core::H160::repeat_byte(2),
        });
        for proxy_type in all_proxy_types() {
            let permitted = proxy_type == ProxyType::Any;
            assert_eq!(
                proxy_type_filter(&proxy_type, &call),
                permitted,
                "{proxy_type:?}"
            );
            assert_eq!(
                allowed_calls(proxy_type).contains("SubtensorModule::associate_pq_evm_key"),
                permitted,
                "{proxy_type:?}",
            );
        }
    }

    #[test]
    fn any_allows_everything_and_deprecated_allow_nothing() {
        assert_eq!(
            allowed_calls(ProxyType::Any),
            &all_runtime_calls() - &group_calls::<ProxyDeniedPqBindCalls>()
        );
        for deprecated in [
            ProxyType::Triumvirate,
            ProxyType::Senate,
            ProxyType::Governance,
            ProxyType::RootWeights,
            ProxyType::GammaSpend,
        ] {
            assert!(allowed_calls(deprecated).is_empty());
        }
    }

    #[test]
    fn proxy_filter_api_matches_dispatch_filter_for_all_pq_keys_calls() {
        use pallet_pq_keys::{
            Call as PqCall, KeyAlg, KeyCommitment, PqScheme, RecoveryTarget, SeedStatement,
        };
        let account = subtensor_runtime_common::AccountId::new([0; 32]);
        let commitment = KeyCommitment {
            alg: KeyAlg::MlDsa65,
            hash: Default::default(),
        };
        let descriptor = subtensor_hashed::Descriptor {
            version: subtensor_hashed::VERSION,
            scheme: subtensor_hashed::Scheme::Sr25519,
            initial_commitment: [1; 32],
        };
        let pq_calls = [
            RuntimeCall::PqKeys(PqCall::migrate_with_proof {
                address: account.clone(),
                descriptor,
                proof: Default::default(),
            }),
            RuntimeCall::PqKeys(PqCall::bind_with_ec_signature {
                scheme: PqScheme::MlDsa65,
                pq_public: Default::default(),
                pq_signature: Default::default(),
            }),
            RuntimeCall::PqKeys(PqCall::set_ec_frozen { frozen: true }),
            RuntimeCall::PqKeys(PqCall::migrate_with_seed_proof {
                address: account.clone(),
                statement: SeedStatement::LedgerEd25519Bip32,
                descriptor,
                proof: Default::default(),
            }),
            RuntimeCall::PqKeys(PqCall::migrate_h160_with_proof {
                address: Default::default(),
                descriptor,
                proof: Default::default(),
            }),
            RuntimeCall::PqKeys(PqCall::bind_h160_with_ec_signature {
                address: Default::default(),
                scheme: PqScheme::MlDsa65,
                pq_public: Default::default(),
                eth_signature: [0; 65],
                pq_signature: Default::default(),
            }),
            RuntimeCall::PqKeys(PqCall::evm_call {
                source: Default::default(),
                target: Default::default(),
                input: Default::default(),
                value: Default::default(),
                gas_limit: 21_000,
                max_fee_per_gas: Default::default(),
                max_priority_fee_per_gas: None,
                access_list: Default::default(),
            }),
            RuntimeCall::PqKeys(PqCall::migrate_with_commitment {
                address: account.clone(),
                commitment,
                proof: Default::default(),
            }),
            RuntimeCall::PqKeys(PqCall::bind_with_commitment { commitment }),
            RuntimeCall::PqKeys(PqCall::migrate_with_seed_commitment {
                address: account,
                statement: SeedStatement::LedgerEd25519Bip32,
                commitment,
                proof: Default::default(),
            }),
            RuntimeCall::PqKeys(PqCall::migrate_h160_with_commitment {
                address: Default::default(),
                commitment,
                proof: Default::default(),
            }),
            RuntimeCall::PqKeys(PqCall::bind_h160_with_commitment {
                address: Default::default(),
                commitment,
                eth_signature: [0; 65],
            }),
            RuntimeCall::PqKeys(PqCall::evm_create {
                source: Default::default(),
                init: Default::default(),
                value: Default::default(),
                gas_limit: 21_000,
                max_fee_per_gas: Default::default(),
                max_priority_fee_per_gas: None,
                access_list: Default::default(),
            }),
            RuntimeCall::PqKeys(PqCall::evm_create2 {
                source: Default::default(),
                init: Default::default(),
                salt: Default::default(),
                value: Default::default(),
                gas_limit: 21_000,
                max_fee_per_gas: Default::default(),
                max_priority_fee_per_gas: None,
                access_list: Default::default(),
            }),
            RuntimeCall::PqKeys(PqCall::governance_recover {
                target: RecoveryTarget::Native(subtensor_runtime_common::AccountId::new([0; 32])),
                scheme: PqScheme::MlDsa65,
                pq_public: Default::default(),
            }),
            RuntimeCall::PqKeys(PqCall::bind_sudo_pq_key {
                scheme: PqScheme::MlDsa44,
                pq_public: Default::default(),
                pq_signature: Default::default(),
            }),
        ];
        for proxy_type in all_proxy_types() {
            let filters = get_proxy_filters(Some(vec![proxy_type as u8]));
            let [info] = filters.as_slice() else {
                panic!(
                    "expected one proxy filter for {proxy_type:?}, got {}",
                    filters.len()
                );
            };
            for call in &pq_calls {
                let metadata = call.get_call_metadata();
                let advertised = match &info.filter_mode {
                    FilterMode::AllowAll => true,
                    FilterMode::Allow(allowed) => allowed.iter().any(|entry| {
                        entry.pallet_name == metadata.pallet_name.as_bytes()
                            && entry.call_name == metadata.function_name.as_bytes()
                    }),
                };
                assert_eq!(
                    advertised,
                    proxy_type.filter(call),
                    "{proxy_type:?}: {}::{} API metadata diverged from dispatch filter",
                    metadata.pallet_name,
                    metadata.function_name
                );
            }
        }
    }

    // Broad proxies are specified subtractively here (all calls minus a few
    // denied groups) and checked against the additive composition in the filter.
    // Because the inventory groups partition every runtime call, the two must
    // agree exactly; a missing or extra group in the filter shows up as a diff.
    #[test]
    fn non_transfer_excludes_transfers_coldkey_swaps_sudo_and_indirect_value_pallets() {
        let denied = &(&group_calls::<BalanceTransferCalls>()
            | &group_calls::<BalanceMaintenanceCalls>())
            | &(&group_calls::<StakeTransferCalls>() | &group_calls::<ColdkeySwapCalls>());
        let denied = &denied | &group_calls::<(EvmCalls, ContractsCalls, CrowdloanCalls)>();
        let denied = &denied | &group_calls::<(SudoCalls, MultisigCalls)>();
        let denied = &denied
            | &group_calls::<(
                BasketTradingCalls,
                GammaSpendCalls,
                GammaCreditCalls,
                GammaTransferCalls,
                GammaDepositAuthorityCalls,
                ServiceCalls,
            )>();
        let denied = &denied | &group_calls::<AnyOnlyProxyCalls>();
        let denied = &denied
            | &group_calls::<(
                MevShieldStoreEncryptedCalls,
                OwnerKeyCalls,
                HashedAccountsCalls,
                LimitOrderApprovalCalls,
                ProtectedAccountCreationCalls,
                MechWeightDelegateCalls,
            )>();
        let denied = &denied | &group_calls::<TaoUsdPriceFeedCalls>();
        let denied = &denied | &group_calls::<(TusdCalls, LiquidityBookCalls, RailsCalls)>();
        let denied = &denied | &group_calls::<(LendingCalls, LendingRootCalls, SwapRootCalls)>();
        assert_eq!(
            allowed_calls(ProxyType::NonTransfer),
            &all_runtime_calls() - &denied
        );
    }

    #[test]
    fn non_fungible_is_everything_but_value_movement_key_swaps_and_sudo() {
        let denied = &(&(&group_calls::<BalanceTransferCalls>()
            | &group_calls::<BalanceMaintenanceCalls>())
            | &(&group_calls::<StakeManagementCalls>() | &group_calls::<StakeTransferCalls>()))
            | &(&(&group_calls::<BurnedRegistrationCalls>()
                | &group_calls::<RootRegistrationCalls>())
                | &(&group_calls::<HotkeySwapCalls>() | &group_calls::<ColdkeySwapCalls>()));
        let denied = &denied | &group_calls::<(EvmCalls, ContractsCalls, CrowdloanCalls)>();
        let denied = &denied
            | &group_calls::<(LockCalls, StakeAndLockCalls, SubtensorValueCalls, SudoCalls)>();
        let denied = &denied | &group_calls::<MultisigCalls>();
        let denied = &denied
            | &group_calls::<(
                BasketTradingCalls,
                GammaSpendCalls,
                GammaCreditCalls,
                GammaTransferCalls,
                GammaDepositAuthorityCalls,
                ServiceCalls,
            )>();
        let denied = &denied | &group_calls::<AnyOnlyProxyCalls>();
        let denied = &denied
            | &group_calls::<(
                MevShieldStoreEncryptedCalls,
                OwnerKeyCalls,
                HashedAccountsCalls,
                LimitOrderApprovalCalls,
                ProtectedAccountCreationCalls,
                MechWeightDelegateCalls,
            )>();
        let denied = &denied | &group_calls::<TaoUsdPriceFeedCalls>();
        let denied = &denied | &group_calls::<(TusdCalls, LiquidityBookCalls, RailsCalls)>();
        let denied = &denied | &group_calls::<(LendingCalls, LendingRootCalls, SwapRootCalls)>();
        assert_eq!(
            allowed_calls(ProxyType::NonFungible),
            &all_runtime_calls() - &denied
        );
    }

    /// Executable-filter proof (the pallet mock allows everything, so this must live in
    /// the runtime): `NonFungible` cannot dispatch the calls that spend, lock or destroy the
    /// principal's TAO/alpha, neither `NonTransfer` nor `NonFungible` can reach Sudo, and
    /// ordinary non-fungible operations still pass. Sudo-capable value-moving delegation
    /// also stays refused through the metadata the runtime API advertises.
    #[test]
    fn non_fungible_cannot_move_value_and_no_non_financial_proxy_reaches_sudo() {
        use subtensor_runtime_common::{AccountId, AlphaBalance, NetUid, TaoBalance};

        let hotkey = AccountId::new([7; 32]);
        let netuid = NetUid::from(1);
        let value_calls = [
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::add_stake_burn {
                hotkey: hotkey.clone(),
                netuid,
                amount: TaoBalance::from(1),
                limit: None,
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::lock_stake {
                hotkey: hotkey.clone(),
                netuid,
                amount: AlphaBalance::from(1),
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::move_lock {
                destination_hotkey: hotkey.clone(),
                netuid,
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::set_perpetual_lock {
                netuid,
                enabled: true,
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::recycle_alpha {
                hotkey: hotkey.clone(),
                amount: AlphaBalance::from(1),
                netuid,
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::burn_alpha {
                hotkey: hotkey.clone(),
                amount: AlphaBalance::from(1),
                netuid,
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::register_network {
                hotkey: hotkey.clone(),
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::register_network_with_identity {
                hotkey: hotkey.clone(),
                identity: None,
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::register_leased_network {
                emissions_share: sp_runtime::Percent::from_percent(10),
                end_block: None,
            }),
        ];
        let sudo_calls = [
            RuntimeCall::Sudo(pallet_sudo::Call::sudo {
                call: alloc::boxed::Box::new(RuntimeCall::Balances(
                    pallet_balances::Call::force_transfer {
                        source: hotkey.clone().into(),
                        dest: hotkey.clone().into(),
                        value: TaoBalance::from(1),
                    },
                )),
            }),
            RuntimeCall::Sudo(pallet_sudo::Call::set_key {
                new: hotkey.clone().into(),
            }),
        ];
        let non_fungible_calls = [
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::set_weights {
                netuid,
                dests: vec![0],
                weights: vec![1],
                version_key: 0,
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::serve_axon {
                netuid,
                version: 1,
                ip: 1,
                port: 1,
                ip_type: 4,
                protocol: 0,
                placeholder1: 0,
                placeholder2: 0,
            }),
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::set_reject_locked_alpha {
                enabled: true,
            }),
        ];

        for call in &value_calls {
            let name = call.get_call_metadata().function_name;
            assert!(
                !ProxyType::NonFungible.filter(call),
                "NonFungible must not dispatch {name}"
            );
            assert!(
                ProxyType::NonTransfer.filter(call),
                "NonTransfer keeps {name}"
            );
            assert!(
                ProxyType::NonCritical.filter(call),
                "NonCritical keeps {name}"
            );
        }
        for call in &sudo_calls {
            let name = call.get_call_metadata().function_name;
            for proxy_type in [
                ProxyType::NonTransfer,
                ProxyType::NonFungible,
                ProxyType::NonCritical,
            ] {
                assert!(
                    !proxy_type.filter(call),
                    "{proxy_type:?} must not dispatch Sudo::{name}"
                );
            }
            assert!(ProxyType::Any.filter(call));
        }
        for call in &non_fungible_calls {
            let name = call.get_call_metadata().function_name;
            assert!(
                ProxyType::NonFungible.filter(call),
                "NonFungible still dispatches {name}"
            );
        }

        // The advertised allowlist agrees with the executable filter.
        for proxy_type in [ProxyType::NonTransfer, ProxyType::NonFungible] {
            let advertised = allowed_calls(proxy_type);
            for call in value_calls.iter().chain(sudo_calls.iter()) {
                let metadata = call.get_call_metadata();
                let name = format!("{}::{}", metadata.pallet_name, metadata.function_name);
                assert_eq!(
                    advertised.contains(&name),
                    proxy_type.filter(call),
                    "{name}"
                );
            }
        }
    }

    /// A `NonTransfer` delegate must not be able to lift the daily spend cap
    /// that limits what a gamma deposit's hotkey may spend.
    // PROTECTED_REGRESSION: non transfer cannot grant itself gamma spending authority; changes require explicit human approval.
    #[test]
    fn non_transfer_cannot_grant_itself_gamma_spending_authority() {
        use subtensor_runtime_common::{AccountId, NetUid};

        let hotkey = AccountId::new([7; 32]);
        let authority_changes = [RuntimeCall::SubtensorModule(
            pallet_subtensor::Call::set_gamma_deposit_daily_spend_cap {
                hotkey,
                netuid: NetUid::from(1),
                daily_spend_cap: None,
            },
        )];

        for call in &authority_changes {
            let metadata = call.get_call_metadata();
            let name = format!("{}::{}", metadata.pallet_name, metadata.function_name);
            assert!(GammaDepositAuthorityCalls::contains(call));
            assert!(
                !ProxyType::NonTransfer.filter(call),
                "NonTransfer must not dispatch {name}"
            );
            assert!(!allowed_calls(ProxyType::NonTransfer).contains(&name));
            assert!(
                ProxyType::NonCritical.filter(call),
                "NonCritical keeps {name}"
            );
        }
    }

    /// Multisig wrappers re-dispatch the inner call on a fresh `Signed(multisig)`
    /// origin that does not carry the proxy filter. Restricted proxies must not
    /// reach them; `Any` still can.
    #[test]
    fn restricted_proxies_cannot_reach_multisig_wrappers() {
        use subtensor_runtime_common::AccountId;

        let other = AccountId::new([3; 32]);
        let inner = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
        let wrappers = [
            RuntimeCall::Multisig(pallet_multisig::Call::as_multi_threshold_1 {
                other_signatories: vec![other.clone()],
                call: alloc::boxed::Box::new(inner.clone()),
            }),
            RuntimeCall::Multisig(pallet_multisig::Call::as_multi {
                threshold: 2,
                other_signatories: vec![other.clone()],
                maybe_timepoint: None,
                call: alloc::boxed::Box::new(inner.clone()),
                max_weight: frame_support::weights::Weight::from_parts(1, 1),
            }),
            RuntimeCall::Multisig(pallet_multisig::Call::as_multi_threshold_1_safe {
                other_signatories: vec![other.clone()],
                call: alloc::boxed::Box::new(inner.clone()),
            }),
            RuntimeCall::Multisig(pallet_multisig::Call::as_multi_safe {
                threshold: 2,
                other_signatories: vec![other],
                maybe_timepoint: None,
                call: alloc::boxed::Box::new(inner),
                max_weight: frame_support::weights::Weight::from_parts(1, 1),
            }),
        ];
        for call in &wrappers {
            let name = call.get_call_metadata().function_name;
            for proxy_type in [
                ProxyType::NonTransfer,
                ProxyType::NonFungible,
                ProxyType::NonCritical,
            ] {
                assert!(
                    !proxy_type.filter(call),
                    "{proxy_type:?} must not dispatch Multisig::{name}"
                );
            }
            assert!(ProxyType::Any.filter(call));
        }
    }

    #[test]
    fn native_evm_deposit_has_transfer_permissions_without_evm_execution_authority() {
        for value in [Some(subtensor_runtime_common::TaoBalance::new(1)), None] {
            let call = RuntimeCall::EVM(pallet_evm::Call::deposit {
                address: sp_core::H160::repeat_byte(1),
                value,
            });
            for proxy_type in all_proxy_types() {
                let expected = matches!(
                    proxy_type,
                    ProxyType::Any | ProxyType::Transfer | ProxyType::NonCritical
                );
                assert_eq!(proxy_type.filter(&call), expected, "{proxy_type:?}");
                assert_eq!(allowed_calls(proxy_type).contains("EVM::deposit"), expected);
            }
        }
    }

    #[test]
    fn safe_derivative_and_pure_calls_retain_ordinary_proxy_policy() {
        use alloc::boxed::Box;
        let calls = [
            RuntimeCall::Utility(pallet_subtensor_utility::Call::as_safe_derivative {
                index: 0,
                call: Box::new(RuntimeCall::System(frame_system::Call::remark {
                    remark: vec![],
                })),
            }),
            RuntimeCall::Proxy(pallet_subtensor_proxy::Call::create_safe_pure {
                proxy_type: ProxyType::Any,
                delay: 0,
                index: 0,
            }),
            RuntimeCall::Proxy(pallet_subtensor_proxy::Call::kill_safe_pure {
                spawner: subtensor_runtime_common::AccountId::new([1; 32]).into(),
                proxy_type: ProxyType::Any,
                index: 0,
                height: 1,
                ext_index: 0,
            }),
        ];
        for call in calls {
            let metadata = call.get_call_metadata();
            let name = format!("{}::{}", metadata.pallet_name, metadata.function_name);
            let is_pure = matches!(
                call,
                RuntimeCall::Proxy(
                    pallet_subtensor_proxy::Call::create_safe_pure { .. }
                        | pallet_subtensor_proxy::Call::kill_safe_pure { .. }
                )
            );
            for proxy_type in all_proxy_types() {
                let expected = if is_pure {
                    matches!(proxy_type, ProxyType::Any)
                } else {
                    matches!(
                        proxy_type,
                        ProxyType::Any
                            | ProxyType::NonTransfer
                            | ProxyType::NonFungible
                            | ProxyType::NonCritical
                    )
                };
                assert_eq!(proxy_type.filter(&call), expected, "{proxy_type:?}: {name}");
                assert_eq!(allowed_calls(proxy_type).contains(&name), expected);
            }
        }
    }

    #[test]
    fn non_critical_is_everything_but_sudo_and_critical_ops() {
        let denied = &(&(&group_calls::<SudoCalls>() | &group_calls::<BurnedRegistrationCalls>())
            | &(&group_calls::<RootRegistrationCalls>() | &group_calls::<CriticalNetworkCalls>()))
            | &group_calls::<ColdkeySwapCalls>();
        let denied = &denied | &group_calls::<(EvmCalls, CrowdloanCalls, MultisigCalls)>();
        let denied = &denied | &group_calls::<(BasketTradingCalls, GammaSpendCalls)>();
        let denied = &denied | &group_calls::<AnyOnlyProxyCalls>();
        let denied = &denied
            | &group_calls::<(
                MevShieldStoreEncryptedCalls,
                OwnerKeyCalls,
                HashedAccountsCalls,
                LimitOrderApprovalCalls,
                ProtectedAccountCreationCalls,
                MechWeightDelegateCalls,
            )>();
        let denied = &denied | &group_calls::<TaoUsdPriceFeedCalls>();
        let denied = &denied | &group_calls::<(TusdCalls, LiquidityBookCalls, RailsCalls)>();
        let denied = &denied | &group_calls::<(LendingCalls, LendingRootCalls, SwapRootCalls)>();
        assert_eq!(
            allowed_calls(ProxyType::NonCritical),
            &all_runtime_calls() - &denied
        );
    }

    #[test]
    fn indirect_value_calls_match_proxy_permissions_and_runtime_api_metadata() {
        use frame_support::weights::Weight;
        use subtensor_runtime_common::{AccountId, TaoBalance};

        let dest = AccountId::new([2; 32]);
        let calls = [
            RuntimeCall::EVM(pallet_evm::Call::call {
                source: Default::default(),
                target: Default::default(),
                input: vec![],
                value: 1.into(),
                gas_limit: 100_000,
                max_fee_per_gas: 1.into(),
                max_priority_fee_per_gas: None,
                nonce: None,
                access_list: vec![],
                authorization_list: Default::default(),
            }),
            RuntimeCall::Contracts(pallet_contracts::Call::call {
                dest: dest.clone().into(),
                value: TaoBalance::from(1),
                gas_limit: Weight::from_parts(100_000, 0),
                storage_deposit_limit: None,
                data: vec![],
            }),
            RuntimeCall::Crowdloan(pallet_crowdloan::Call::create {
                deposit: TaoBalance::from(1),
                min_contribution: TaoBalance::from(1),
                cap: TaoBalance::from(10),
                end: 100,
                call: None,
                target_address: Some(dest),
            }),
            RuntimeCall::Crowdloan(pallet_crowdloan::Call::contribute {
                crowdloan_id: 0,
                amount: TaoBalance::from(1),
            }),
            RuntimeCall::Crowdloan(pallet_crowdloan::Call::finalize { crowdloan_id: 0 }),
        ];

        for proxy_type in [
            ProxyType::Any,
            ProxyType::NonCritical,
            ProxyType::NonTransfer,
            ProxyType::NonFungible,
        ] {
            // This is the metadata provider exposed by ProxyFilterRuntimeApi.
            let infos = get_proxy_filters(Some(vec![proxy_type as u8]));
            assert_eq!(infos.len(), 1);
            let info = infos.first().unwrap();
            assert_eq!(info.proxy_type, proxy_type as u8);
            for call in &calls {
                let metadata = call.get_call_metadata();
                let recreates_origin = matches!(metadata.pallet_name, "Crowdloan" | "EVM");
                // Crowdloan wrappers re-dispatch as the real coldkey; they stay on Any
                // only. EVM precompiles also recreate an unrestricted origin.
                let expected = match proxy_type {
                    ProxyType::Any => true,
                    ProxyType::NonCritical => !recreates_origin,
                    ProxyType::NonTransfer | ProxyType::NonFungible => false,
                    _ => false,
                };
                let executable = proxy_type.filter(call);
                let advertised = match &info.filter_mode {
                    FilterMode::AllowAll => true,
                    FilterMode::Allow(allowed) => allowed.iter().any(|info| {
                        info.pallet_name == metadata.pallet_name.as_bytes()
                            && info.call_name == metadata.function_name.as_bytes()
                    }),
                };
                assert_eq!(
                    executable, expected,
                    "{proxy_type:?}: {}::{} executable filter",
                    metadata.pallet_name, metadata.function_name,
                );
                assert_eq!(
                    advertised, executable,
                    "{proxy_type:?}: {}::{} runtime API metadata",
                    metadata.pallet_name, metadata.function_name,
                );
            }
        }
    }

    #[test]
    fn superset_relations_match_allowed_call_sets() {
        let proxy_types = all_proxy_types();
        let mut violations = Vec::new();

        for parent in &proxy_types {
            let parent_calls = allowed_calls(*parent);
            for child in &proxy_types {
                if !parent.is_superset(child) {
                    continue;
                }

                let child_calls = allowed_calls(*child);
                let missing = child_calls
                    .difference(&parent_calls)
                    .cloned()
                    .collect::<Vec<_>>();

                if !missing.is_empty() {
                    violations.push(format!(
                        "{:?}.is_superset({:?}) is missing:\n{}",
                        parent,
                        child,
                        missing
                            .iter()
                            .map(|call| format!("  {}", call))
                            .collect::<Vec<_>>()
                            .join("\n")
                    ));
                }
            }
        }

        assert!(
            violations.is_empty(),
            "is_superset claims proxy permissions that the parent filter does not allow:\n{}",
            violations.join("\n\n")
        );
    }

    #[test]
    fn non_transfer_superset_is_explicit_allowlist() {
        let actual = all_proxy_types()
            .into_iter()
            .filter(|proxy_type| ProxyType::NonTransfer.is_superset(proxy_type))
            .collect::<BTreeSet<_>>();
        let expected = [
            ProxyType::Owner,
            ProxyType::NonTransfer,
            ProxyType::Senate,
            ProxyType::NonFungible,
            ProxyType::Triumvirate,
            ProxyType::Governance,
            ProxyType::Staking,
            ProxyType::Registration,
            ProxyType::RootWeights,
            ProxyType::ChildKeys,
            ProxyType::SwapHotkey,
            ProxyType::RootClaim,
            ProxyType::Validate,
            ProxyType::Weights,
            ProxyType::Lock,
        ]
        .into_iter()
        .collect::<BTreeSet<_>>();

        assert_eq!(actual, expected);
    }

    /// `Weights` sits strictly inside `Validate`, and `NonTransfer` covers both.
    /// `is_superset` governs onward `add_proxy` grants: only `Any` and
    /// `NonTransfer` can actually hand out either type, since neither `Validate`
    /// nor `Weights` reaches `Proxy::add_proxy`; the `Validate` ⊇ `Weights` arm
    /// records the call-set containment.
    #[test]
    fn validate_and_weights_superset_ordering() {
        let supersets = |child: ProxyType| {
            all_proxy_types()
                .into_iter()
                .filter(|parent| parent.is_superset(&child))
                .collect::<BTreeSet<_>>()
        };
        assert_eq!(
            supersets(ProxyType::Weights),
            [
                ProxyType::Any,
                ProxyType::NonTransfer,
                ProxyType::Validate,
                ProxyType::Weights,
            ]
            .into_iter()
            .collect::<BTreeSet<_>>()
        );
        assert_eq!(
            supersets(ProxyType::Validate),
            [ProxyType::Any, ProxyType::NonTransfer, ProxyType::Validate]
                .into_iter()
                .collect::<BTreeSet<_>>()
        );
        assert!(!ProxyType::Weights.is_superset(&ProxyType::Validate));
        assert!(allowed_calls(ProxyType::Weights).is_subset(&allowed_calls(ProxyType::Validate)));
        assert!(allowed_calls(ProxyType::Validate).len() > allowed_calls(ProxyType::Weights).len());
    }

    #[test]
    fn staking_is_a_strict_superset_of_root_claim() {
        assert!(ProxyType::Staking.is_superset(&ProxyType::RootClaim));
        assert!(!ProxyType::RootClaim.is_superset(&ProxyType::Staking));
        assert!(allowed_calls(ProxyType::RootClaim).is_subset(&allowed_calls(ProxyType::Staking)));
        assert!(
            allowed_calls(ProxyType::Staking).len() > allowed_calls(ProxyType::RootClaim).len()
        );
    }

    #[test]
    fn owner_allows_only_owner_settable_config() {
        let owner = allowed_calls(ProxyType::Owner);
        // Owner-settable subnet params + subnet identity.
        assert!(owner.contains("AdminUtils::sudo_set_serving_rate_limit"));
        assert!(owner.contains("AdminUtils::sudo_set_max_difficulty"));
        assert!(owner.contains("AdminUtils::sudo_set_min_difficulty"));
        assert!(owner.contains("AdminUtils::sudo_set_difficulty"));
        assert!(owner.contains("AdminUtils::sudo_set_network_pow_registration_allowed"));
        assert!(owner.contains("SubtensorModule::set_subnet_identity"));
        // Canonical owner-or-root tempo control lives in AdminUtils; deprecated
        // Subtensor entry points remain available for encoded-call compatibility.
        assert!(owner.contains("AdminUtils::sudo_set_tempo"));
        assert!(owner.contains("AdminUtils::sudo_set_activity_cutoff_factor"));
        assert!(owner.contains("SubtensorModule::set_tempo"));
        assert!(owner.contains("SubtensorModule::set_activity_cutoff_factor"));
        // Bounded, netuid-scoped owner remark replaces unbounded System::remark*.
        assert!(owner.contains("SubtensorModule::subnet_owner_remark"));
        assert!(!owner.contains("System::remark"));
        assert!(!owner.contains("System::remark_with_event"));
        // Privileged System calls remain denied.
        assert!(!owner.contains("System::set_code"));
        assert!(!owner.contains("System::set_storage"));
        // Root-only admin is not owner-settable (gated by `ensure_root`).
        assert!(!owner.contains("AdminUtils::sudo_set_kappa"));
        assert!(!owner.contains("AdminUtils::sudo_set_total_issuance"));
        assert!(!owner.contains("AdminUtils::swap_authorities"));
        // Never owner-key rotation.
        assert!(!owner.contains("AdminUtils::sudo_set_sn_owner_hotkey"));
        // Exactly subnet identity (including subnet_owner_remark) and owner-settable management config.
        let expected =
            &group_calls::<SubnetIdentityCalls>() | &group_calls::<SubnetManagementCalls>();
        assert_eq!(owner, &expected | &group_calls::<UniversalGrantCalls>());

        // Verify direct filter execution for ProxyType::Owner.
        let remark_call =
            RuntimeCall::SubtensorModule(pallet_subtensor::Call::subnet_owner_remark {
                netuid: subtensor_runtime_common::NetUid::from(1u16),
                remark: b"ownership-challenge".to_vec(),
            });
        let sys_remark = RuntimeCall::System(frame_system::Call::remark {
            remark: b"x".to_vec(),
        });
        let sys_remark_event = RuntimeCall::System(frame_system::Call::remark_with_event {
            remark: b"x".to_vec(),
        });
        assert!(proxy_type_filter(&ProxyType::Owner, &remark_call));
        assert!(!proxy_type_filter(&ProxyType::Owner, &sys_remark));
        assert!(!proxy_type_filter(&ProxyType::Owner, &sys_remark_event));
    }

    #[test]
    fn subnet_lease_boundaries() {
        let lease = allowed_calls(ProxyType::SubnetLeaseBeneficiary);
        // Can activate and tune the subnet's owner-settable params...
        assert!(lease.contains("SubtensorModule::start_call"));
        assert!(lease.contains("SubtensorModule::set_subnet_identity"));
        assert!(lease.contains("AdminUtils::sudo_set_serving_rate_limit"));
        assert!(lease.contains("SubtensorModule::set_service"));
        // ...but not root-only params, owner keys, authorities, or lease teardown.
        assert!(!lease.contains("AdminUtils::sudo_set_kappa"));
        assert!(!lease.contains("AdminUtils::sudo_set_total_issuance"));
        assert!(!lease.contains("AdminUtils::sudo_set_sn_owner_hotkey"));
        assert!(!lease.contains("AdminUtils::swap_authorities"));
        assert!(!lease.contains("SubtensorModule::terminate_lease"));
    }

    #[test]
    fn narrow_proxies_have_exact_allow_lists() {
        assert_eq!(
            allowed_calls(ProxyType::Transfer),
            expected(&[
                "Balances::transfer_keep_alive",
                "Balances::transfer_allow_death",
                "Balances::transfer_all",
                "EVM::deposit",
                "SubtensorModule::transfer_stake",
                "SubtensorModule::transfer_stake_and_hotkey",
                "SubtensorModule::transfer_gamma",
            ])
        );
        assert_eq!(
            allowed_calls(ProxyType::SmallTransfer),
            expected(&[
                "Balances::transfer_keep_alive",
                "Balances::transfer_allow_death",
                "SubtensorModule::transfer_stake",
                "SubtensorModule::transfer_stake_and_hotkey",
            ])
        );
        assert_eq!(
            allowed_calls(ProxyType::Staking),
            expected(&[
                "SubtensorModule::add_collateral",
                "SubtensorModule::add_stake",
                "SubtensorModule::add_stake_limit",
                "SubtensorModule::remove_stake",
                "SubtensorModule::remove_stake_limit",
                "SubtensorModule::remove_stake_full_limit",
                "SubtensorModule::unstake_all",
                "SubtensorModule::unstake_all_alpha",
                "SubtensorModule::move_stake",
                "SubtensorModule::move_stake_limit",
                "SubtensorModule::set_min_collateral",
                "SubtensorModule::stake_into_basket",
                "SubtensorModule::redeem_basket",
                "SubtensorModule::swap_stake",
                "SubtensorModule::swap_stake_limit",
                "SubtensorModule::claim_root",
                "SubtensorModule::claim_root_with_hotkey",
            ])
        );
        assert_eq!(
            allowed_calls(ProxyType::Lock),
            expected(&[
                "SubtensorModule::lock_stake",
                "SubtensorModule::move_lock",
                "SubtensorModule::set_perpetual_lock",
            ])
        );
        assert_eq!(
            allowed_calls(ProxyType::Registration),
            expected(&[
                "SubtensorModule::register",
                "SubtensorModule::register_limit",
                "SubtensorModule::burned_register",
                "SubtensorModule::pow_register",
            ])
        );
        assert_eq!(
            allowed_calls(ProxyType::ChildKeys),
            expected(&[
                "SubtensorModule::set_children",
                "SubtensorModule::set_childkey_take",
            ])
        );
        assert_eq!(
            allowed_calls(ProxyType::SwapHotkey),
            expected(&[
                "SubtensorModule::swap_hotkey",
                "SubtensorModule::swap_hotkey_v2",
            ])
        );
        assert_eq!(
            allowed_calls(ProxyType::RootClaim),
            expected(&[
                "SubtensorModule::claim_root",
                "SubtensorModule::claim_root_with_hotkey",
            ])
        );
        assert_eq!(
            allowed_calls(ProxyType::BasketTrading),
            expected(&[
                "SubtensorModule::swap_basket",
                "SubtensorModule::swap_basket_many",
            ])
        );
        assert_eq!(
            allowed_calls(ProxyType::SudoUncheckedSetCode),
            expected(&["Sudo::sudo_unchecked_weight"])
        );
        assert_eq!(
            allowed_calls(ProxyType::Weights),
            expected_calls(&[
                "SubtensorModule::batch_commit_weights",
                "SubtensorModule::batch_reveal_weights",
                "SubtensorModule::batch_set_weights",
                "SubtensorModule::commit_crv3_mechanism_weights",
                "SubtensorModule::commit_mechanism_weights",
                "SubtensorModule::commit_mechanism_weights_for",
                "SubtensorModule::commit_timelocked_mechanism_weights",
                "SubtensorModule::commit_timelocked_mechanism_weights_for",
                "SubtensorModule::commit_timelocked_weights",
                "SubtensorModule::commit_weights",
                "SubtensorModule::reveal_mechanism_weights",
                "SubtensorModule::reveal_mechanism_weights_for",
                "SubtensorModule::reveal_weights",
                "SubtensorModule::set_mechanism_weights",
                "SubtensorModule::set_mechanism_weights_for",
                "SubtensorModule::set_weights",
            ])
        );
        assert_eq!(
            allowed_calls(ProxyType::Validate),
            expected_calls(&[
                "Commitments::set_commitment",
                "SubtensorModule::associate_evm_key",
                "SubtensorModule::batch_commit_weights",
                "SubtensorModule::batch_reveal_weights",
                "SubtensorModule::batch_set_weights",
                "SubtensorModule::commit_crv3_mechanism_weights",
                "SubtensorModule::commit_mechanism_weights",
                "SubtensorModule::commit_mechanism_weights_for",
                "SubtensorModule::commit_timelocked_mechanism_weights",
                "SubtensorModule::commit_timelocked_mechanism_weights_for",
                "SubtensorModule::commit_timelocked_weights",
                "SubtensorModule::commit_weights",
                "SubtensorModule::reveal_mechanism_weights",
                "SubtensorModule::reveal_mechanism_weights_for",
                "SubtensorModule::reveal_weights",
                "SubtensorModule::serve_axon",
                "SubtensorModule::serve_axon_tls",
                "SubtensorModule::serve_prometheus",
                "SubtensorModule::set_mechanism_weights",
                "SubtensorModule::set_mechanism_weights_for",
                "SubtensorModule::set_weights",
            ])
        );
    }

    /// Per-type deny proof for the `Validate` / `Weights` hotkey-operations grants. Every
    /// inventory group that moves, locks, burns or spends value, rotates a key,
    /// changes take or child keys, or re-dispatches on a fresh / inherited origin
    /// (`Utility`, `Proxy`, `Multisig`, `Sudo`, `MevShield::store_encrypted`,
    /// EVM, Contracts, Crowdloan) is disjoint from both allow-lists. Because the
    /// inventory groups partition every runtime call, a new value-moving call
    /// that lands in one of these groups is covered without editing this test.
    #[test]
    fn validate_and_weights_reach_no_value_key_or_wrapper_call() {
        let forbidden = group_calls::<(
            BalanceTransferCalls,
            BalanceMaintenanceCalls,
            StakeManagementCalls,
            StakeTransferCalls,
            BurnedRegistrationCalls,
            RootRegistrationCalls,
            FaucetCalls,
            HotkeySwapCalls,
            ColdkeySwapCalls,
            CriticalNetworkCalls,
            ChildKeyCalls,
            RootClaimCalls,
            BasketTradingCalls,
            GammaSpendCalls,
            GammaCreditCalls,
            GammaTransferCalls,
            GammaDepositAuthorityCalls,
            ServiceCalls,
            LockCalls,
            StakeAndLockCalls,
            SubtensorValueCalls,
            OwnerKeyCalls,
        )>();
        let forbidden = &forbidden
            | &group_calls::<(
                SudoCalls,
                MultisigCalls,
                MevShieldStoreEncryptedCalls,
                MevShieldCalls,
                EvmCalls,
                EthereumCalls,
                ContractsCalls,
                CrowdloanCalls,
                UtilityCalls,
                ProxyCalls,
                SchedulerCalls,
                PreimageCalls,
                SwapCalls,
                LimitOrdersCalls,
                SubnetManagementCalls,
                RootConfigCalls,
            )>();
        // `SubtensorCommonCalls` still holds take changes, identity, and the
        // coldkey-side association calls; none of them belong to a hotkey grant.
        let forbidden =
            &forbidden | &group_calls::<(SubtensorCommonCalls, MechWeightDelegateCalls)>();

        for proxy_type in [ProxyType::Validate, ProxyType::Weights] {
            let leaked = allowed_calls(proxy_type)
                .intersection(&forbidden)
                .cloned()
                .collect::<Vec<_>>();
            assert!(
                leaked.is_empty(),
                "{proxy_type:?} reaches forbidden calls: {leaked:?}"
            );
        }
    }

    /// `Validate` reaches `Commitments::set_commitment`, which reserves
    /// `InitialDeposit + fields * FieldDeposit` from the real. The "no value
    /// movement" claim for `Validate` holds only while both are zero, so raising
    /// either constant must force this grant to be re-evaluated.
    #[test]
    fn validate_commitment_grant_relies_on_zero_commitment_deposit() {
        use subtensor_runtime_common::{TaoBalance, Token};

        assert_eq!(crate::CommitmentInitialDeposit::get(), TaoBalance::ZERO);
        assert_eq!(crate::CommitmentFieldDeposit::get(), TaoBalance::ZERO);
    }

    /// Executable-filter proof for `Validate` / `Weights`: value-moving, key, and
    /// wrapper calls are refused at dispatch (not only in the advertised
    /// metadata); `Weights` also refuses the serving / association / commitment
    /// calls that `Validate` admits; and the advertised allow-lists agree with the
    /// filter for every call checked.
    #[test]
    fn validate_and_weights_executable_filter_denies_value_moves() {
        use alloc::boxed::Box;
        use frame_support::weights::Weight;
        use frame_system::Call as SystemCall;
        use pallet_balances::Call as BalancesCall;
        use pallet_subtensor::Call as SubtensorCall;
        use pallet_subtensor_proxy::Call as ProxyCall;
        use pallet_subtensor_utility::Call as UtilityCall;
        use subtensor_runtime_common::{AccountId, AlphaBalance, NetUid, TaoBalance};

        let hotkey = AccountId::new([7u8; 32]);
        let other = AccountId::new([3u8; 32]);
        let netuid = NetUid::from(1);
        let set_weights = RuntimeCall::SubtensorModule(SubtensorCall::set_weights {
            netuid,
            dests: vec![0],
            weights: vec![1],
            version_key: 0,
        });

        let value_or_wrapper_calls = [
            RuntimeCall::Balances(BalancesCall::transfer_keep_alive {
                dest: other.clone().into(),
                value: TaoBalance::from(1),
            }),
            RuntimeCall::Balances(BalancesCall::transfer_all {
                dest: other.clone().into(),
                keep_alive: false,
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::add_stake {
                hotkey: hotkey.clone(),
                netuid,
                amount_staked: TaoBalance::from(1),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::remove_stake {
                hotkey: hotkey.clone(),
                netuid,
                amount_unstaked: AlphaBalance::from(1),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::unstake_all {
                hotkey: hotkey.clone(),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::transfer_stake {
                destination_coldkey: other.clone(),
                hotkey: hotkey.clone(),
                origin_netuid: netuid,
                destination_netuid: netuid,
                alpha_amount: AlphaBalance::from(1),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::move_stake {
                origin_hotkey: hotkey.clone(),
                destination_hotkey: other.clone(),
                origin_netuid: netuid,
                destination_netuid: netuid,
                alpha_amount: AlphaBalance::from(1),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::swap_basket {
                hotkey: hotkey.clone(),
                origin_netuid: netuid,
                destination_netuid: NetUid::from(2),
                amount: AlphaBalance::from(1),
                min_amount_out: 0,
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::stake_into_basket {
                hotkey: hotkey.clone(),
                amount_staked: TaoBalance::from(1),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::claim_root_with_hotkey {
                hotkey: hotkey.clone(),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::burned_register {
                netuid,
                hotkey: hotkey.clone(),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::root_register {
                hotkey: hotkey.clone(),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::swap_hotkey {
                hotkey: hotkey.clone(),
                new_hotkey: other.clone(),
                netuid: None,
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::set_children {
                hotkey: hotkey.clone(),
                netuid,
                children: vec![],
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::increase_take {
                hotkey: hotkey.clone(),
                take: sp_runtime::PerU16::from_percent(1),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::burn_alpha {
                hotkey: hotkey.clone(),
                amount: AlphaBalance::from(1),
                netuid,
            }),
            RuntimeCall::Utility(UtilityCall::batch {
                calls: vec![set_weights.clone()],
            }),
            RuntimeCall::Utility(UtilityCall::batch_all {
                calls: vec![set_weights.clone()],
            }),
            RuntimeCall::Utility(UtilityCall::with_weight {
                call: Box::new(set_weights.clone()),
                weight: Weight::zero(),
            }),
            RuntimeCall::Proxy(ProxyCall::add_proxy {
                delegate: other.clone().into(),
                proxy_type: ProxyType::Weights,
                delay: 0,
            }),
            RuntimeCall::Proxy(ProxyCall::set_real_pays_fee {
                delegate: other.clone().into(),
                pays_fee: true,
            }),
            RuntimeCall::Multisig(pallet_multisig::Call::as_multi_threshold_1 {
                other_signatories: vec![other.clone()],
                call: Box::new(set_weights.clone()),
            }),
            RuntimeCall::Sudo(pallet_sudo::Call::sudo {
                call: Box::new(set_weights.clone()),
            }),
            RuntimeCall::MevShield(pallet_shield::Call::store_encrypted {
                encrypted_call: Default::default(),
            }),
            RuntimeCall::EVM(pallet_evm::Call::call {
                source: Default::default(),
                target: Default::default(),
                input: vec![],
                value: 0.into(),
                gas_limit: 100_000,
                max_fee_per_gas: 1.into(),
                max_priority_fee_per_gas: None,
                nonce: None,
                access_list: vec![],
                authorization_list: Default::default(),
            }),
            RuntimeCall::System(SystemCall::remark { remark: vec![] }),
        ];
        let validate_only_calls = [
            RuntimeCall::SubtensorModule(SubtensorCall::serve_axon {
                netuid,
                version: 1,
                ip: 1,
                port: 1,
                ip_type: 4,
                protocol: 0,
                placeholder1: 0,
                placeholder2: 0,
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::serve_prometheus {
                netuid,
                version: 1,
                ip: 1,
                port: 1,
                ip_type: 4,
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::associate_evm_key {
                netuid,
                evm_key: Default::default(),
                block_number: 0,
                signature: sp_core::ecdsa::Signature::from_raw([0u8; 65]),
            }),
            RuntimeCall::Commitments(pallet_commitments::Call::set_commitment {
                netuid,
                info: Box::default(),
            }),
        ];
        let weight_calls = [
            set_weights.clone(),
            RuntimeCall::SubtensorModule(SubtensorCall::commit_weights {
                netuid,
                commit_hash: Default::default(),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::reveal_weights {
                netuid,
                uids: vec![0],
                values: vec![1],
                salt: vec![],
                version_key: 0,
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::batch_set_weights {
                netuids: vec![codec::Compact(netuid)],
                weights: vec![vec![(codec::Compact(0u16), codec::Compact(1u16))]],
                version_keys: vec![codec::Compact(0u64)],
            }),
        ];

        let advertised = |proxy_type: ProxyType, call: &RuntimeCall| {
            let metadata = call.get_call_metadata();
            allowed_calls(proxy_type).contains(&format!(
                "{}::{}",
                metadata.pallet_name, metadata.function_name
            ))
        };

        for call in &value_or_wrapper_calls {
            let name = call.get_call_metadata().function_name;
            for proxy_type in [ProxyType::Validate, ProxyType::Weights] {
                assert!(
                    !proxy_type.filter(call),
                    "{proxy_type:?} must not dispatch {name}"
                );
                assert!(
                    !advertised(proxy_type, call),
                    "{proxy_type:?} advertises {name}"
                );
            }
        }
        for call in &validate_only_calls {
            let name = call.get_call_metadata().function_name;
            assert!(
                ProxyType::Validate.filter(call),
                "Validate dispatches {name}"
            );
            assert!(
                !ProxyType::Weights.filter(call),
                "Weights must not dispatch {name}"
            );
            assert!(advertised(ProxyType::Validate, call));
            assert!(!advertised(ProxyType::Weights, call));
        }
        for call in &weight_calls {
            let name = call.get_call_metadata().function_name;
            for proxy_type in [ProxyType::Validate, ProxyType::Weights] {
                assert!(proxy_type.filter(call), "{proxy_type:?} dispatches {name}");
                assert!(advertised(proxy_type, call));
            }
        }
        // The broad grants that already covered these hotkey operations keep them.
        for call in weight_calls.iter().chain(validate_only_calls.iter()) {
            let name = call.get_call_metadata().function_name;
            for proxy_type in [
                ProxyType::NonTransfer,
                ProxyType::NonFungible,
                ProxyType::NonCritical,
            ] {
                assert!(proxy_type.filter(call), "{proxy_type:?} keeps {name}");
            }
        }
    }

    // The newer calls that leaked through `main`'s denylists must stay denied
    // for every broad proxy.
    #[test]
    fn tightened_denylist_leaks_stay_denied() {
        for proxy_type in [
            ProxyType::NonTransfer,
            ProxyType::NonFungible,
            ProxyType::NonCritical,
        ] {
            let allowed = allowed_calls(proxy_type);
            assert!(!allowed.contains("SubtensorModule::reset_coldkey_swap"));
            assert!(!allowed.contains("SubtensorModule::reset_coldkey_swap_keep_locked"));
            assert!(!allowed.contains("SubtensorModule::swap_coldkey"));
            assert!(!allowed.contains("SubtensorModule::schedule_swap_coldkey"));
            assert!(!allowed.contains("Multisig::as_multi_threshold_1"));
            assert!(!allowed.contains("Multisig::as_multi"));
            assert!(!allowed.contains("Multisig::as_multi_threshold_1_safe"));
            assert!(!allowed.contains("Multisig::as_multi_safe"));
            assert!(!allowed.contains("Crowdloan::finalize"));
            assert!(!allowed.contains("Sudo::sudo"));
            assert!(!allowed.contains("MevShield::store_encrypted"));
            assert!(!allowed.contains("LimitOrders::authorize_order"));
            assert!(!allowed.contains("Utility::as_protected_derivative"));
            assert!(!allowed.contains("Proxy::create_protected_pure"));
            assert!(!allowed.contains("Proxy::announce"));
            assert!(!allowed.contains("AdminUtils::sudo_set_sn_owner_hotkey"));
        }
        // `root_dissolve_network` leaked into NonCritical specifically.
        assert!(
            !allowed_calls(ProxyType::NonCritical)
                .contains("SubtensorModule::root_dissolve_network")
        );
    }

    // The SmallTransfer / SudoUncheckedSetCode metadata must carry their
    // amount / nested-call constraints.
    #[test]
    fn conditional_proxies_expose_constraints() {
        use subtensor_runtime_common::CallConstraint;

        let small = match proxy_filter_mode(ProxyType::SmallTransfer) {
            FilterMode::Allow(infos) => infos,
            FilterMode::AllowAll => vec![],
        };
        assert!(
            small
                .iter()
                .filter(|info| !UniversalGrantCalls::call_infos().contains(info))
                .all(|info| matches!(info.constraint, Some(CallConstraint::ParamLessThan { .. })))
        );

        let set_code = match proxy_filter_mode(ProxyType::SudoUncheckedSetCode) {
            FilterMode::Allow(infos) => infos,
            FilterMode::AllowAll => vec![],
        };
        assert!(set_code.iter().any(|info| matches!(
            &info.constraint,
            Some(CallConstraint::NestedCallMustBe { pallet_name, call_name, .. })
            if pallet_name == b"System" && call_name == b"set_code"
        )));
    }

    // The name-based golden tests above don't exercise the amount / nested-call
    // predicates, so check them directly through the filter.
    #[test]
    fn small_transfer_enforces_amount_limits() {
        use frame_system::Call as SystemCall;
        use pallet_balances::Call as BalancesCall;
        use pallet_subtensor::Call as SubtensorCall;
        use subtensor_runtime_common::{
            AccountId, AlphaBalance, NetUid, SMALL_ALPHA_TRANSFER_LIMIT, SMALL_TRANSFER_LIMIT,
            TaoBalance,
        };

        let dest = AccountId::new([2u8; 32]);

        let balance_transfer = |value: TaoBalance| {
            RuntimeCall::Balances(BalancesCall::transfer_allow_death {
                dest: dest.clone().into(),
                value,
            })
        };
        let stake_transfer = |alpha_amount: AlphaBalance| {
            RuntimeCall::SubtensorModule(SubtensorCall::transfer_stake {
                destination_coldkey: dest.clone(),
                hotkey: dest.clone(),
                origin_netuid: NetUid::from(1),
                destination_netuid: NetUid::from(1),
                alpha_amount,
            })
        };

        // Strictly-below the limit is allowed; at the limit is denied.
        assert!(proxy_type_filter(
            &ProxyType::SmallTransfer,
            &balance_transfer(TaoBalance::from(1))
        ));
        assert!(!proxy_type_filter(
            &ProxyType::SmallTransfer,
            &balance_transfer(SMALL_TRANSFER_LIMIT)
        ));
        assert!(proxy_type_filter(
            &ProxyType::SmallTransfer,
            &stake_transfer(AlphaBalance::from(1))
        ));
        assert!(!proxy_type_filter(
            &ProxyType::SmallTransfer,
            &stake_transfer(SMALL_ALPHA_TRANSFER_LIMIT)
        ));

        // A non-transfer call is never a small transfer.
        let remark = RuntimeCall::System(SystemCall::remark { remark: vec![] });
        assert!(!proxy_type_filter(&ProxyType::SmallTransfer, &remark));

        // `Transfer` is unconditional: the at-limit amount still passes.
        assert!(proxy_type_filter(
            &ProxyType::Transfer,
            &balance_transfer(SMALL_TRANSFER_LIMIT)
        ));
    }

    /// `BasketTrading` admits only the single- and multi-leg basket trade calls, no other
    /// narrow proxy admits either call, and broad proxies include them only where
    /// value-moving stake calls are allowed.
    #[test]
    fn basket_trading_proxy_grants_exactly_swap_basket() {
        use frame_system::Call as SystemCall;
        use pallet_subtensor::Call as SubtensorCall;
        use subtensor_runtime_common::{AccountId, AlphaBalance, NetUid, TaoBalance};

        let hotkey = AccountId::new([7u8; 32]);
        let swap_basket = RuntimeCall::SubtensorModule(SubtensorCall::swap_basket {
            hotkey: hotkey.clone(),
            origin_netuid: NetUid::from(1),
            destination_netuid: NetUid::from(2),
            amount: AlphaBalance::from(1),
            min_amount_out: 0,
        });
        let swap_basket_many = RuntimeCall::SubtensorModule(SubtensorCall::swap_basket_many {
            hotkey: hotkey.clone(),
            legs: sp_runtime::BoundedVec::truncate_from(vec![(
                NetUid::from(1),
                NetUid::from(2),
                AlphaBalance::from(1),
                0,
            )]),
        });
        let stake_into_basket = RuntimeCall::SubtensorModule(SubtensorCall::stake_into_basket {
            hotkey: hotkey.clone(),
            amount_staked: TaoBalance::from(1),
        });
        let claim = RuntimeCall::SubtensorModule(SubtensorCall::claim_root_with_hotkey { hotkey });
        let remark = RuntimeCall::System(SystemCall::remark { remark: vec![] });

        // The trading proxy admits the trade and nothing adjacent to it.
        assert!(proxy_type_filter(&ProxyType::BasketTrading, &swap_basket));
        assert!(proxy_type_filter(
            &ProxyType::BasketTrading,
            &swap_basket_many
        ));
        for denied in [&stake_into_basket, &claim, &remark] {
            assert!(!proxy_type_filter(&ProxyType::BasketTrading, denied));
        }

        // No other narrow proxy can be used to trade the basket.
        for narrow in [
            ProxyType::Owner,
            ProxyType::Staking,
            ProxyType::Registration,
            ProxyType::Transfer,
            ProxyType::SmallTransfer,
            ProxyType::RootClaim,
            ProxyType::ChildKeys,
            ProxyType::SwapHotkey,
            ProxyType::SubnetLeaseBeneficiary,
            ProxyType::SudoUncheckedSetCode,
            ProxyType::RootWeights,
            ProxyType::Validate,
            ProxyType::Weights,
            ProxyType::Lock,
            ProxyType::Lending,
        ] {
            assert!(
                !proxy_type_filter(&narrow, &swap_basket),
                "{narrow:?} must not admit swap_basket"
            );
            assert!(
                !proxy_type_filter(&narrow, &swap_basket_many),
                "{narrow:?} must not admit swap_basket_many"
            );
        }

        // Only `Any` may trade among the broad proxies; `NonFungible` (no value movement)
        // may not. `NonTransfer` / `NonCritical` are pinned separately below.
        assert!(proxy_type_filter(&ProxyType::Any, &swap_basket));
        assert!(proxy_type_filter(&ProxyType::Any, &swap_basket_many));
        assert!(!proxy_type_filter(&ProxyType::NonFungible, &swap_basket));
        assert!(!proxy_type_filter(
            &ProxyType::NonFungible,
            &swap_basket_many
        ));

        // Superset relation: only `Any` covers the trading grant.
        let supersets = all_proxy_types()
            .into_iter()
            .filter(|proxy_type| proxy_type.is_superset(&ProxyType::BasketTrading))
            .collect::<BTreeSet<_>>();
        assert_eq!(
            supersets,
            [ProxyType::Any, ProxyType::BasketTrading]
                .into_iter()
                .collect::<BTreeSet<_>>()
        );
    }

    /// Basket trades need the explicit `BasketTrading` grant: the broad `NonTransfer` and
    /// `NonCritical` delegations do not admit them (PR #3150 calibration pass §5.6), so an
    /// existing delegate does not gain trading power at upgrade without opting in.
    #[test]
    fn broad_proxies_do_not_admit_swap_basket_without_explicit_grant() {
        use pallet_subtensor::Call as SubtensorCall;
        use subtensor_runtime_common::{AccountId, AlphaBalance, NetUid};

        let swap_basket = RuntimeCall::SubtensorModule(SubtensorCall::swap_basket {
            hotkey: AccountId::new([7u8; 32]),
            origin_netuid: NetUid::from(1),
            destination_netuid: NetUid::from(2),
            amount: AlphaBalance::from(1),
            min_amount_out: 0,
        });
        let swap_basket_many = RuntimeCall::SubtensorModule(SubtensorCall::swap_basket_many {
            hotkey: AccountId::new([7u8; 32]),
            legs: sp_runtime::BoundedVec::truncate_from(vec![(
                NetUid::from(1),
                NetUid::from(2),
                AlphaBalance::from(1),
                0,
            )]),
        });
        for broad in [ProxyType::NonTransfer, ProxyType::NonCritical] {
            assert!(
                !proxy_type_filter(&broad, &swap_basket),
                "{broad:?} must not admit swap_basket"
            );
            assert!(!allowed_calls(broad).contains("SubtensorModule::swap_basket"));
            assert!(!proxy_type_filter(&broad, &swap_basket_many));
            assert!(!allowed_calls(broad).contains("SubtensorModule::swap_basket_many"));
        }
        assert!(proxy_type_filter(&ProxyType::BasketTrading, &swap_basket));
        assert!(proxy_type_filter(
            &ProxyType::BasketTrading,
            &swap_basket_many
        ));
    }

    /// `Lending` admits only the seven open/close position calls, never root
    /// lending admin calls, transfers, staking, or anything else. Only `Any`
    /// and `Lending` itself are supersets; broad proxies keep the group denied.
    #[test]
    fn lending_proxy_grants_exactly_lending_calls() {
        use frame_system::Call as SystemCall;
        use pallet_balances::Call as BalancesCall;
        use pallet_lending::Call as LendingCall;
        use pallet_subtensor::Call as SubtensorCall;
        use subtensor_runtime_common::{AccountId, NetUid, TaoBalance};

        let hotkey = AccountId::new([7u8; 32]);
        let netuid = NetUid::from(1);
        let open_short = RuntimeCall::Lending(LendingCall::open_short {
            netuid,
            q: 1,
            collateral: 1,
            min_tao_out: 0,
        });
        let open_short_with_root_stake =
            RuntimeCall::Lending(LendingCall::open_short_with_root_stake {
                netuid,
                q: 1,
                collateral: 1,
                min_tao_out: 0,
                hotkey: hotkey.clone(),
            });
        let close_short = RuntimeCall::Lending(LendingCall::close_short {
            netuid,
            max_tao_in: 1,
        });
        let open_long = RuntimeCall::Lending(LendingCall::open_long {
            netuid,
            lifted_tao: 1,
            collateral_alpha: 1,
            hotkey: hotkey.clone(),
        });
        let close_long = RuntimeCall::Lending(LendingCall::close_long { netuid });
        let open_buy_long = RuntimeCall::Lending(LendingCall::open_buy_long {
            netuid,
            lifted_tao: 1,
            collateral_alpha: 1,
            hotkey: hotkey.clone(),
            min_alpha_out: 0,
        });
        let close_buy_long = RuntimeCall::Lending(LendingCall::close_buy_long { netuid });
        let set_is_shorting_enabled =
            RuntimeCall::Lending(LendingCall::set_is_shorting_enabled { enabled: true });
        let transfer = RuntimeCall::Balances(BalancesCall::transfer_keep_alive {
            dest: hotkey.clone().into(),
            value: TaoBalance::from(1),
        });
        let add_stake = RuntimeCall::SubtensorModule(SubtensorCall::add_stake {
            hotkey: hotkey.clone(),
            netuid,
            amount_staked: TaoBalance::from(1),
        });
        let claim = RuntimeCall::SubtensorModule(SubtensorCall::claim_root_with_hotkey {
            hotkey: hotkey.clone(),
        });
        let remark = RuntimeCall::System(SystemCall::remark { remark: vec![] });

        let allowed = [
            &open_short,
            &open_short_with_root_stake,
            &close_short,
            &open_long,
            &close_long,
            &open_buy_long,
            &close_buy_long,
        ];
        for call in allowed {
            assert!(
                proxy_type_filter(&ProxyType::Lending, call),
                "Lending must admit {call:?}"
            );
            assert!(proxy_type_filter(&ProxyType::Any, call));
        }
        for denied in [
            &set_is_shorting_enabled,
            &transfer,
            &add_stake,
            &claim,
            &remark,
        ] {
            assert!(
                !proxy_type_filter(&ProxyType::Lending, denied),
                "Lending must deny {denied:?}"
            );
        }

        for narrow in [
            ProxyType::Owner,
            ProxyType::Staking,
            ProxyType::Registration,
            ProxyType::Transfer,
            ProxyType::SmallTransfer,
            ProxyType::RootClaim,
            ProxyType::ChildKeys,
            ProxyType::SwapHotkey,
            ProxyType::SubnetLeaseBeneficiary,
            ProxyType::SudoUncheckedSetCode,
            ProxyType::RootWeights,
            ProxyType::BasketTrading,
            ProxyType::Validate,
            ProxyType::Weights,
            ProxyType::Lock,
            ProxyType::GammaSpend,
        ] {
            for call in allowed {
                assert!(
                    !proxy_type_filter(&narrow, call),
                    "{narrow:?} must not admit {call:?}"
                );
            }
        }

        for broad in [
            ProxyType::NonTransfer,
            ProxyType::NonCritical,
            ProxyType::NonFungible,
        ] {
            for call in allowed {
                assert!(
                    !proxy_type_filter(&broad, call),
                    "{broad:?} must not admit {call:?}"
                );
            }
            assert!(!allowed_calls(broad).contains("Lending::open_short"));
            assert!(!allowed_calls(broad).contains("Lending::open_short_with_root_stake"));
            assert!(!allowed_calls(broad).contains("Lending::set_is_shorting_enabled"));
        }

        let supersets = all_proxy_types()
            .into_iter()
            .filter(|proxy_type| proxy_type.is_superset(&ProxyType::Lending))
            .collect::<BTreeSet<_>>();
        assert_eq!(
            supersets,
            [ProxyType::Any, ProxyType::Lending]
                .into_iter()
                .collect::<BTreeSet<_>>()
        );
    }

    #[test]
    fn sudo_unchecked_set_code_only_matches_set_code() {
        use alloc::boxed::Box;
        use frame_support::weights::Weight;
        use frame_system::Call as SystemCall;
        use pallet_sudo::Call as SudoCall;

        let unchecked = |inner: RuntimeCall| {
            RuntimeCall::Sudo(SudoCall::sudo_unchecked_weight {
                call: Box::new(inner),
                weight: Weight::zero(),
            })
        };
        let set_code = RuntimeCall::System(SystemCall::set_code { code: vec![] });
        let remark = RuntimeCall::System(SystemCall::remark { remark: vec![] });

        // Allowed only when wrapping `System::set_code`.
        assert!(proxy_type_filter(
            &ProxyType::SudoUncheckedSetCode,
            &unchecked(set_code.clone())
        ));
        assert!(!proxy_type_filter(
            &ProxyType::SudoUncheckedSetCode,
            &unchecked(remark)
        ));
        // `Sudo::sudo` (checked) never matches, even wrapping set_code.
        let checked = RuntimeCall::Sudo(SudoCall::sudo {
            call: Box::new(set_code),
        });
        assert!(!proxy_type_filter(
            &ProxyType::SudoUncheckedSetCode,
            &checked
        ));
    }

    #[test]
    fn add_stake_and_lock_proxy_permissions_are_least_privilege() {
        let call_name = "SubtensorModule::add_stake_and_lock";
        assert!(!allowed_calls(ProxyType::Lock).contains(call_name));
        assert!(!allowed_calls(ProxyType::Staking).contains(call_name));
        assert!(allowed_calls(ProxyType::NonTransfer).contains(call_name));
        assert!(allowed_calls(ProxyType::NonCritical).contains(call_name));
        assert!(allowed_calls(ProxyType::Any).contains(call_name));
    }
}

#[cfg(test)]
mod pow_proxy_tests {
    use super::*;
    use pallet_subtensor::Call;
    use subtensor_runtime_common::{AccountId, NetUid};

    #[test]
    fn pow_and_legacy_burn_registration_have_distinct_proxy_permissions() {
        let hotkey = AccountId::new([7; 32]);
        let coldkey = AccountId::new([8; 32]);
        let netuid = NetUid::from(1);
        let pow = RuntimeCall::SubtensorModule(Call::pow_register {
            netuid,
            work_block: 1,
            nonce: 0,
            work: [0; 32],
            hotkey: hotkey.clone(),
        });
        let legacy = RuntimeCall::SubtensorModule(Call::register {
            netuid,
            block_number: 1,
            nonce: 0,
            work: vec![],
            hotkey,
            coldkey,
        });
        assert!(ProxyType::Registration.filter(&pow));
        assert!(ProxyType::Registration.filter(&legacy));
        assert!(ProxyType::NonFungible.filter(&pow));
        assert!(!ProxyType::NonFungible.filter(&legacy));
        assert!(ProxyType::NonCritical.filter(&pow));
        assert!(!ProxyType::NonCritical.filter(&legacy));
        assert!(!ProxyType::Staking.filter(&pow));
    }

    // PROTECTED_REGRESSION: permanent PQ bindings are excluded from every proxy type; changes require explicit human approval.
    #[test]
    #[allow(clippy::expect_used)]
    fn all_proxy_types_exclude_permanent_key_binding_calls() {
        use pallet_pq_keys::{Call, KeyAlg, KeyCommitment, PqScheme};
        let commitment = KeyCommitment {
            alg: KeyAlg::MlDsa65,
            hash: Default::default(),
        };
        let calls = [
            RuntimeCall::PqKeys(Call::bind_with_ec_signature {
                scheme: PqScheme::MlDsa65,
                pq_public: Default::default(),
                pq_signature: Default::default(),
            }),
            RuntimeCall::PqKeys(Call::bind_with_commitment { commitment }),
            RuntimeCall::PqKeys(Call::bind_h160_with_ec_signature {
                address: Default::default(),
                scheme: PqScheme::MlDsa65,
                pq_public: Default::default(),
                eth_signature: [0; 65],
                pq_signature: Default::default(),
            }),
            RuntimeCall::PqKeys(Call::bind_h160_with_commitment {
                address: Default::default(),
                commitment,
                eth_signature: [0; 65],
            }),
        ];
        for call in calls {
            for value in 0..=u8::from(ProxyType::Lending) {
                let proxy_type = ProxyType::try_from(value).expect("known proxy type");
                assert!(!proxy_type.filter(&call), "{proxy_type:?} allowed {call:?}");
            }
        }
    }

    #[test]
    fn restricted_proxies_cannot_set_mech_weight_delegate() {
        let delegate = AccountId::new([9; 32]);
        let call = RuntimeCall::SubtensorModule(Call::set_mech_weight_delegate {
            netuid: NetUid::from(1),
            mecid: subtensor_runtime_common::MechId::MAIN,
            delegate: Some(delegate),
        });
        assert!(ProxyType::Any.filter(&call));
        for restricted in [
            ProxyType::NonTransfer,
            ProxyType::NonFungible,
            ProxyType::NonCritical,
            ProxyType::Validate,
            ProxyType::Weights,
        ] {
            assert!(
                !restricted.filter(&call),
                "{restricted:?} must not dispatch set_mech_weight_delegate"
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod frozen_ec_tests {
    use super::*;
    use crate::{Runtime, RuntimeOrigin};
    use frame_support::dispatch::DispatchInfo;
    use pallet_subtensor::Call as SubtensorCall;
    use sp_core::H256;
    use sp_runtime::{
        AccountId32, BuildStorage, MultiAddress,
        traits::{TransactionExtension, TxBaseImplication},
        transaction_validity::{InvalidTransaction, TransactionSource},
    };
    use subtensor_runtime_common::{NetUid, TaoBalance};

    fn who() -> AccountId32 {
        AccountId32::new([7; 32])
    }

    /// Runs the real `CheckPqBinding` classical-signer check while `EcFrozen` is set.
    fn frozen_classical_validate(call: &RuntimeCall) -> bool {
        let mut ext: sp_io::TestExternalities = frame_system::GenesisConfig::<Runtime>::default()
            .build_storage()
            .unwrap()
            .into();
        ext.execute_with(|| {
            pallet_pq_keys::EcFrozen::<Runtime>::put(true);
            match pallet_pq_keys::CheckPqBinding::<Runtime>::new().validate(
                RuntimeOrigin::signed(who()),
                call,
                &DispatchInfo::default(),
                0,
                (),
                &TxBaseImplication(()),
                TransactionSource::External,
            ) {
                Ok(_) => true,
                Err(e) => {
                    assert_eq!(e, InvalidTransaction::Call.into());
                    false
                }
            }
        })
    }

    fn set_weights() -> RuntimeCall {
        RuntimeCall::SubtensorModule(SubtensorCall::set_weights {
            netuid: NetUid::from(1),
            dests: vec![0],
            weights: vec![1],
            version_key: 0,
        })
    }
    fn commit_weights() -> RuntimeCall {
        RuntimeCall::SubtensorModule(SubtensorCall::commit_weights {
            netuid: NetUid::from(1),
            commit_hash: H256::zero(),
        })
    }
    fn reveal_weights() -> RuntimeCall {
        RuntimeCall::SubtensorModule(SubtensorCall::reveal_weights {
            netuid: NetUid::from(1),
            uids: vec![0],
            values: vec![1],
            salt: vec![0],
            version_key: 0,
        })
    }
    fn subnet_hparam() -> RuntimeCall {
        RuntimeCall::AdminUtils(pallet_admin_utils::Call::sudo_set_immunity_period {
            netuid: NetUid::from(1),
            immunity_period: 10,
        })
    }
    fn transfer() -> RuntimeCall {
        RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
            dest: MultiAddress::Id(AccountId32::new([8; 32])),
            value: 1u64.into(),
        })
    }
    fn add_stake() -> RuntimeCall {
        RuntimeCall::SubtensorModule(SubtensorCall::add_stake {
            hotkey: AccountId32::new([9; 32]),
            netuid: NetUid::from(1),
            amount_staked: TaoBalance::new(1),
        })
    }
    fn batch(calls: Vec<RuntimeCall>) -> RuntimeCall {
        RuntimeCall::Utility(pallet_subtensor_utility::Call::batch_all { calls })
    }

    #[test]
    fn freeze_keeps_weight_setting_and_hparams_for_classical_keys() {
        for call in [
            set_weights(),
            commit_weights(),
            reveal_weights(),
            subnet_hparam(),
            batch(vec![commit_weights(), reveal_weights(), set_weights()]),
            RuntimeCall::Utility(pallet_subtensor_utility::Call::force_batch {
                calls: vec![set_weights(), subnet_hparam()],
            }),
            RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
                real: MultiAddress::Id(AccountId32::new([10; 32])),
                force_proxy_type: None,
                call: Box::new(set_weights()),
            }),
        ] {
            assert!(FrozenEcAllowedCalls::contains(&call), "{call:?}");
            assert!(frozen_classical_validate(&call), "{call:?}");
        }
    }

    #[test]
    fn freeze_blocks_classical_lease_termination_including_wrapped() {
        let terminate = RuntimeCall::SubtensorModule(SubtensorCall::terminate_lease {
            lease_id: 1,
            hotkey: AccountId32::new([9; 32]),
        });
        for call in [
            terminate.clone(),
            batch(vec![set_weights(), terminate.clone()]),
            RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
                real: MultiAddress::Id(AccountId32::new([10; 32])),
                force_proxy_type: None,
                call: Box::new(terminate),
            }),
        ] {
            assert!(!FrozenEcAllowedCalls::contains(&call), "{call:?}");
            assert!(!frozen_classical_validate(&call), "{call:?}");
        }
    }

    #[test]
    fn freeze_still_blocks_classical_fund_movement_including_wrapped() {
        for call in [
            transfer(),
            add_stake(),
            batch(vec![set_weights(), transfer()]),
            batch(vec![batch(vec![add_stake()])]),
            RuntimeCall::Proxy(pallet_subtensor_proxy::Call::proxy {
                real: MultiAddress::Id(AccountId32::new([10; 32])),
                force_proxy_type: None,
                call: Box::new(transfer()),
            }),
            RuntimeCall::Utility(pallet_subtensor_utility::Call::as_derivative {
                index: 0,
                call: Box::new(transfer()),
            }),
        ] {
            assert!(!FrozenEcAllowedCalls::contains(&call), "{call:?}");
            assert!(!frozen_classical_validate(&call), "{call:?}");
        }
    }
}
