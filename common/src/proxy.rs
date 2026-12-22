use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::traits::{Contains, GetCallIndex, GetCallName, PalletInfoAccess};
use scale_info::TypeInfo;
use sp_runtime::Vec;
use subtensor_macros::freeze_struct;

/// Shared proxy filter model exposed by the runtime API.
///
/// Runtime filtering remains the source of truth. This metadata is the client-facing
/// allowlist view of the same rules.
/// Stable proxy type identifiers used on-chain and by RPC clients.
#[derive(
    Copy,
    Clone,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Encode,
    Decode,
    DecodeWithMemTracking,
    Debug,
    MaxEncodedLen,
    TypeInfo,
)]
pub enum ProxyType {
    Any,
    Owner,
    NonCritical,
    NonTransfer,
    Senate,
    NonFungible, // Nothing involving moving TAO
    Triumvirate,
    Governance,
    /// Manage stake positions and claim accumulated root dividends.
    Staking,
    Registration,
    Transfer,
    SmallTransfer,
    RootWeights, // Deprecated
    ChildKeys,
    SudoUncheckedSetCode,
    SwapHotkey,
    SubnetLeaseBeneficiary,
    RootClaim,
    BasketTrading,
    /// Operate a validator hotkey: weights, serving, commitments, EVM-key
    /// association. Never stake, transfer, or key rotation.
    Validate,
    /// Submit weights only (set / commit / reveal). A strict subset of
    /// `Validate` for third-party weight setters.
    Weights,
    /// Control the complete stake conviction-lock lifecycle. The delegate can
    /// lock up to the account's subnet stake, target any existing hotkey, move
    /// the lock, and toggle perpetual locking. Moving between hotkeys owned by
    /// different coldkeys forfeits accrued conviction. This does not permit
    /// adding, removing, or transferring stake positions.
    Lock,
    /// Spend gamma deposits only (`spend_gamma`).
    GammaSpend,
    /// Open and close lending positions only (`open_short`,
    /// `open_short_with_root_stake`, `close_short`, `open_long`, `close_long`,
    /// `open_buy_long`, `close_buy_long`). A Lending delegate can lock the
    /// principal's root stake as short collateral and put that stake at risk.
    /// Never root lending admin calls.
    Lending,
    /// Sign off-chain account messaging statements on behalf of the principal.
    /// Permits no on-chain extrinsics.
    Messaging,
}

impl TryFrom<u8> for ProxyType {
    type Error = ();

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Any),
            1 => Ok(Self::Owner),
            2 => Ok(Self::NonCritical),
            3 => Ok(Self::NonTransfer),
            4 => Ok(Self::Senate),
            5 => Ok(Self::NonFungible),
            6 => Ok(Self::Triumvirate),
            7 => Ok(Self::Governance),
            8 => Ok(Self::Staking),
            9 => Ok(Self::Registration),
            10 => Ok(Self::Transfer),
            11 => Ok(Self::SmallTransfer),
            12 => Ok(Self::RootWeights),
            13 => Ok(Self::ChildKeys),
            14 => Ok(Self::SudoUncheckedSetCode),
            15 => Ok(Self::SwapHotkey),
            16 => Ok(Self::SubnetLeaseBeneficiary),
            17 => Ok(Self::RootClaim),
            18 => Ok(Self::BasketTrading),
            19 => Ok(Self::Validate),
            20 => Ok(Self::Weights),
            21 => Ok(Self::Lock),
            22 => Ok(Self::GammaSpend),
            23 => Ok(Self::Lending),
            24 => Ok(Self::Messaging),
            _ => Err(()),
        }
    }
}

impl From<ProxyType> for u8 {
    fn from(proxy_type: ProxyType) -> Self {
        match proxy_type {
            ProxyType::Any => 0,
            ProxyType::Owner => 1,
            ProxyType::NonCritical => 2,
            ProxyType::NonTransfer => 3,
            ProxyType::Senate => 4,
            ProxyType::NonFungible => 5,
            ProxyType::Triumvirate => 6,
            ProxyType::Governance => 7,
            ProxyType::Staking => 8,
            ProxyType::Registration => 9,
            ProxyType::Transfer => 10,
            ProxyType::SmallTransfer => 11,
            ProxyType::RootWeights => 12,
            ProxyType::ChildKeys => 13,
            ProxyType::SudoUncheckedSetCode => 14,
            ProxyType::SwapHotkey => 15,
            ProxyType::SubnetLeaseBeneficiary => 16,
            ProxyType::RootClaim => 17,
            ProxyType::BasketTrading => 18,
            ProxyType::Validate => 19,
            ProxyType::Weights => 20,
            ProxyType::Lock => 21,
            ProxyType::GammaSpend => 22,
            ProxyType::Lending => 23,
            ProxyType::Messaging => 24,
        }
    }
}

impl ProxyType {
    pub fn is_deprecated(&self) -> bool {
        matches!(
            self,
            Self::Triumvirate
                | Self::Senate
                | Self::Governance
                | Self::RootWeights
                | Self::GammaSpend
        )
    }
}

impl Default for ProxyType {
    fn default() -> Self {
        Self::Any
    }
}

/// Extra constraint attached to an allowed call.
#[derive(Clone, PartialEq, Eq, Encode, Decode, Debug, TypeInfo)]
pub enum CallConstraint {
    /// The named numeric parameter must be lower than `limit`.
    ParamLessThan { param_name: Vec<u8>, limit: u128 },
    /// The named boxed call parameter must target this pallet/call pair.
    NestedCallMustBe {
        param_name: Vec<u8>,
        pallet_name: Vec<u8>,
        call_name: Vec<u8>,
    },
}

/// Runtime call identity exposed in proxy filter metadata.
#[freeze_struct("85f86877d3d9b870")]
#[derive(Clone, PartialEq, Eq, Encode, Decode, Debug, TypeInfo)]
pub struct CallInfo {
    /// Runtime pallet name.
    pub pallet_name: Vec<u8>,
    /// Runtime pallet index.
    pub pallet_index: u8,
    /// Pallet call name.
    pub call_name: Vec<u8>,
    /// Pallet call index.
    pub call_index: u8,
    /// Optional value or nested-call constraint.
    pub constraint: Option<CallConstraint>,
}

pub fn call_info_by_name<P: PalletInfoAccess, C: GetCallName + GetCallIndex>(
    name: &str,
) -> CallInfo {
    let names = C::get_call_names();
    let indices = C::get_call_indices();
    let pos = names
        .iter()
        .position(|n| *n == name)
        .unwrap_or_else(|| panic!("Call '{}' not found in pallet '{}'", name, P::name()));

    CallInfo {
        pallet_name: P::name().as_bytes().to_vec(),
        pallet_index: P::index() as u8,
        call_name: name.as_bytes().to_vec(),
        call_index: indices
            .get(pos)
            .copied()
            .unwrap_or_else(|| panic!("Call '{}' index out of bounds in '{}'", name, P::name())),
        constraint: None,
    }
}

/// Metadata view for a call filter group.
///
/// Implementations should be generated from the same rules as the executable
/// filter so clients and runtime behavior cannot drift.
pub trait CallFilterMetadata {
    fn call_infos() -> Vec<CallInfo>;
}

/// A reusable filter group: executable predicate plus metadata for clients.
pub trait CallFilterGroup<Call>: Contains<Call> + CallFilterMetadata {}

impl<T, Call> CallFilterGroup<Call> for T where T: Contains<Call> + CallFilterMetadata {}

impl CallFilterMetadata for () {
    fn call_infos() -> Vec<CallInfo> {
        Vec::new()
    }
}

#[impl_trait_for_tuples::impl_for_tuples(1, 32)]
impl CallFilterMetadata for Tuple {
    fn call_infos() -> Vec<CallInfo> {
        let mut infos = Vec::new();
        for_tuples!( #( infos.extend(Tuple::call_infos()); )* );
        infos
    }
}

/// Public metadata model for a proxy filter.
#[derive(Clone, PartialEq, Eq, Encode, Decode, Debug, TypeInfo)]
pub enum FilterMode {
    /// All runtime calls are allowed.
    AllowAll,
    /// Only listed calls are allowed. An empty list means deny all.
    Allow(Vec<CallInfo>),
}

/// Runtime API response for one proxy type.
#[freeze_struct("288413f4da5ab4ee")]
#[derive(Clone, PartialEq, Eq, Encode, Decode, Debug, TypeInfo)]
pub struct ProxyFilterInfo {
    pub proxy_type: u8,
    pub name: Vec<u8>,
    pub deprecated: bool,
    pub filter_mode: FilterMode,
}

#[freeze_struct("b0cce66ed9b2451b")]
#[derive(Clone, PartialEq, Eq, Encode, Decode, Debug, TypeInfo)]
pub struct ProxyTypeInfo {
    pub name: Vec<u8>,
    pub index: u8,
    pub deprecated: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every stored `ProxyDefinition` carries the SCALE variant index, so the
    /// `u8` mapping, the declaration order, and the wire encoding must agree
    /// for every variant. A reordered or renumbered variant would silently
    /// change what an existing on-chain delegation is allowed to do.
    #[test]
    fn proxy_type_indices_are_pinned_to_scale_encoding() {
        let mut seen = 0u32;
        for index in 0u8..=u8::MAX {
            let Ok(proxy_type) = ProxyType::try_from(index) else {
                continue;
            };
            seen = seen.saturating_add(1);
            assert_eq!(u8::from(proxy_type), index, "{proxy_type:?} round trip");
            assert_eq!(
                proxy_type.encode(),
                vec![index],
                "{proxy_type:?} SCALE index"
            );
        }
        assert_eq!(seen, 25, "ProxyType variant count");
    }

    #[test]
    fn validate_and_weights_have_stable_indices() {
        assert_eq!(u8::from(ProxyType::BasketTrading), 18);
        assert_eq!(u8::from(ProxyType::Validate), 19);
        assert_eq!(u8::from(ProxyType::Weights), 20);
        assert_eq!(u8::from(ProxyType::Lock), 21);
        assert_eq!(ProxyType::try_from(19), Ok(ProxyType::Validate));
        assert_eq!(ProxyType::try_from(20), Ok(ProxyType::Weights));
        assert_eq!(ProxyType::try_from(21), Ok(ProxyType::Lock));
        assert_eq!(u8::from(ProxyType::GammaSpend), 22);
        assert_eq!(ProxyType::try_from(22), Ok(ProxyType::GammaSpend));
        assert_eq!(u8::from(ProxyType::Lending), 23);
        assert_eq!(ProxyType::try_from(23), Ok(ProxyType::Lending));
        assert_eq!(u8::from(ProxyType::Messaging), 24);
        assert_eq!(ProxyType::try_from(24), Ok(ProxyType::Messaging));
        assert_eq!(ProxyType::try_from(25), Err(()));
        assert!(!ProxyType::Validate.is_deprecated());
        assert!(!ProxyType::Weights.is_deprecated());
        assert!(!ProxyType::Lock.is_deprecated());
        assert!(!ProxyType::Lending.is_deprecated());
        assert!(!ProxyType::Messaging.is_deprecated());
    }
}
