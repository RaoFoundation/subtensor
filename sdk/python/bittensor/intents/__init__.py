"""Declarative intents: mutations as serializable, plannable, policy-gated data.

Importing this package registers every intent. Use the concrete intent classes
directly, or discover/build them by name via the registry helpers.
"""

from ._money import ALL, UNBOUNDED, Money, Spend
from .association import AssociateEvmKey, AssociateHotkey, DisassociateHotkey
from .base import Intent
from .batch import Batch
from .children import DecreaseTake, IncreaseTake, SetChildkeyTake, SetChildren, SetTake
from .coldkey import (
    ClearColdkeySwapAnnouncement,
    DisputeColdkeySwap,
    SwapColdkey,
    SwapColdkeyAnnounced,
)
from .collateral import AddCollateral, SetMinCollateral
from .commitments import SetChannelCommitment, SetCommitBurn
from .crowdloan import (
    ContributeCrowdloan,
    CreateCrowdloan,
    DissolveCrowdloan,
    FinalizeCrowdloan,
    RefundCrowdloan,
    SetCrowdloanMaxContribution,
    UpdateCrowdloanCap,
    UpdateCrowdloanEnd,
    UpdateCrowdloanMinContribution,
    WithdrawCrowdloan,
)
from .emission_weights import SetSubnetEmissionWeights
from .evm import EvmWithdraw, FundEvmKey
from .gamma import (
    CloseGammaDeposit,
    DepositGamma,
    MintGamma,
    MintGammaWithStake,
    MoveGamma,
    SetGammaDepositDailySpendCap,
    SpendGamma,
    TransferGamma,
    WithdrawGamma,
)
from .governance import (
    SetMechanismCount,
    StakeBurn,
    TrimNullSubnetBatch,
    TrimSubnet,
    UpdateSymbol,
)
from .hyperparameters import OWNER_HYPERPARAMETERS, SetHyperparameter
from .identity import SetIdentity, SetSubnetIdentity
from .leasing import RegisterLeasedNetwork, TerminateLease
from .lending import CloseBuyLong, CloseLong, CloseShort, OpenBuyLong, OpenLong, OpenShort
from .lending_admin import (
    SetBuyLongingEnabled,
    SetLendingParams,
    SetLongingEnabled,
    SetLongParams,
    SetShortFunding,
    SetShortingEnabled,
    SetShortParams,
)
from .limit_orders import (
    AuthorizeOrder,
    CancelOrder,
    ExecuteBatchedOrders,
    ExecuteOrders,
)
from .lock import LockStake, MoveLock, SetPerpetualLock, SetRejectLockedAlpha
from .messaging import SetMessagingSpace
from .multisig import (
    MultisigApprove,
    MultisigCancel,
    MultisigExecute,
    MultisigThreshold1,
)
from .plan import Plan, Policy
from .proxy import (
    PROXY_TYPES,
    AddProxy,
    AnnounceProxyCall,
    CreatePureProxy,
    ExecuteProxyAnnounced,
    KillPureProxy,
    RejectProxyAnnouncement,
    RemoveProxies,
    RemoveProxy,
    RemoveProxyAnnouncement,
)
from .registration import (
    BurnedRegister,
    ClaimRoot,
    ClaimRootWithHotkey,
    PowRegister,
    RegisterSubnet,
    RootRegister,
    StartCall,
    SwapHotkey,
)
from .registry import REGISTRY, build, list_tools, register
from .remark import Remark
from .root import SetRootClaimThreshold, SetSubnetEmissionEnabled, SetSubnetGammaEmissionWhitelisted
from .serving import ResetAxon, ServeAxon, ServeAxonTls, ServePrometheus, SetService
from .staking import (
    AddStake,
    AddStakeLimit,
    MoveStake,
    MoveSwapStake,
    RemoveStake,
    RemoveStakeLimit,
    SetAutoStake,
    SetRejectStakingHotkeyGrowth,
    StakeIntoBasket,
    SwapBasket,
    SwapBasketMany,
    SwapStake,
    TransferStake,
    UnstakeAll,
    UnstakeAllAlpha,
)
from .transfer import Transfer, TransferAll
from .weights import (
    CommitWeightHash,
    CommitWeights,
    RevealWeights,
    SetMechWeightDelegate,
    SetWeights,
    normalize,
)

__all__ = [
    "ALL",
    "OWNER_HYPERPARAMETERS",
    "PROXY_TYPES",
    "REGISTRY",
    "UNBOUNDED",
    "AddCollateral",
    "AddProxy",
    "AddStake",
    "AddStakeLimit",
    "AnnounceProxyCall",
    "AssociateEvmKey",
    "AssociateHotkey",
    "AuthorizeOrder",
    "Batch",
    "BurnedRegister",
    "CancelOrder",
    "ClaimRoot",
    "ClaimRootWithHotkey",
    "ClearColdkeySwapAnnouncement",
    "CloseBuyLong",
    "CloseGammaDeposit",
    "CloseLong",
    "CloseShort",
    "CommitWeightHash",
    "CommitWeights",
    "ContributeCrowdloan",
    "CreateCrowdloan",
    "CreatePureProxy",
    "DecreaseTake",
    "DepositGamma",
    "DisassociateHotkey",
    "DisputeColdkeySwap",
    "DissolveCrowdloan",
    "EvmWithdraw",
    "ExecuteBatchedOrders",
    "ExecuteOrders",
    "ExecuteProxyAnnounced",
    "FinalizeCrowdloan",
    "FundEvmKey",
    "IncreaseTake",
    "Intent",
    "KillPureProxy",
    "LockStake",
    "MintGamma",
    "MintGammaWithStake",
    # Money vocabulary: what money fields accept (Money), the drain sentinel
    # (ALL), and the spend contract for policy checks (Spend / UNBOUNDED).
    "Money",
    "MoveGamma",
    "MoveLock",
    "MoveStake",
    "MoveSwapStake",
    "MultisigApprove",
    "MultisigCancel",
    "MultisigExecute",
    "MultisigThreshold1",
    "OpenBuyLong",
    "OpenLong",
    "OpenShort",
    "Plan",
    "Policy",
    "PowRegister",
    "RefundCrowdloan",
    "RegisterLeasedNetwork",
    "RegisterSubnet",
    "RejectProxyAnnouncement",
    "Remark",
    "RemoveProxies",
    "RemoveProxy",
    "RemoveProxyAnnouncement",
    "RemoveStake",
    "RemoveStakeLimit",
    "ResetAxon",
    "RevealWeights",
    "RootRegister",
    "ServeAxon",
    "ServeAxonTls",
    "ServePrometheus",
    "SetAutoStake",
    "SetBuyLongingEnabled",
    "SetChannelCommitment",
    "SetChildkeyTake",
    "SetChildren",
    "SetCommitBurn",
    "SetCrowdloanMaxContribution",
    "SetGammaDepositDailySpendCap",
    "SetHyperparameter",
    "SetIdentity",
    "SetLendingParams",
    "SetLongParams",
    "SetLongingEnabled",
    "SetMechWeightDelegate",
    "SetMechanismCount",
    "SetMessagingSpace",
    "SetMinCollateral",
    "SetPerpetualLock",
    "SetRejectLockedAlpha",
    "SetRejectStakingHotkeyGrowth",
    "SetRootClaimThreshold",
    "SetService",
    "SetShortFunding",
    "SetShortParams",
    "SetShortingEnabled",
    "SetSubnetEmissionEnabled",
    "SetSubnetEmissionWeights",
    "SetSubnetGammaEmissionWhitelisted",
    "SetSubnetIdentity",
    "SetTake",
    "SetWeights",
    "Spend",
    "SpendGamma",
    "StakeBurn",
    "StakeIntoBasket",
    "StartCall",
    "SwapBasket",
    "SwapBasketMany",
    "SwapColdkey",
    "SwapColdkeyAnnounced",
    "SwapHotkey",
    "SwapStake",
    "TerminateLease",
    "Transfer",
    "TransferAll",
    "TransferGamma",
    "TransferStake",
    "TrimNullSubnetBatch",
    "TrimSubnet",
    "UnstakeAll",
    "UnstakeAllAlpha",
    "UpdateCrowdloanCap",
    "UpdateCrowdloanEnd",
    "UpdateCrowdloanMinContribution",
    "UpdateSymbol",
    "WithdrawCrowdloan",
    "WithdrawGamma",
    "build",
    "list_tools",
    "normalize",
    "register",
]
