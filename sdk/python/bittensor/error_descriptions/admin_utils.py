"""Chain error descriptions declared (first) by the `AdminUtils` pallet."""

from __future__ import annotations

DESCRIPTIONS: dict[str, str] = {
    "CollateralDrainRatioOutOfBounds": (
        "`sudo_set_collateral_drain_ratio` was given a value that is zero, negative, or above "
        "`MaxCollateralDrainRatio` (10). The drain ratio must be strictly positive — with no "
        "other exit path for miner collateral, a ratio of zero would make locked collateral "
        "permanently unrecoverable. Pass a `drain_ratio` in the range (0, 10]."
    ),
    "CollateralLockShareTooHigh": (
        "`sudo_set_collateral_lock_share` was given a value above `MaxCollateralLockShare` "
        "(62258, ~95% of u16::MAX). The burned share of the registration price must stay "
        "strictly positive so re-registration always pays a nonzero, floating burn. Lower the "
        "`lock_share` argument to at most 62258."
    ),
    "GrandpaChangeDelayMustBeZero": (
        "`schedule_grandpa_change` was given a nonzero `in_blocks` delay. GRANDPA authority "
        "changes submitted through AdminUtils must activate at the end of the current block so "
        "the authority set and its set ID remain consistent. Pass `in_blocks=0`."
    ),
    "InvalidSlhProofOfPossession": (
        "An authority proof of possession is malformed, uses an unsupported scheme, or does "
        "not verify against its authority key. Supply the exact proof length for the selected "
        "scheme (ML-DSA-44: 2,420 bytes; ML-DSA-65: 3,309 bytes; ML-DSA-87: 4,627 bytes; "
        "SLH-DSA-SHAKE-128s: 7,856 bytes) for the matching Aura and GRANDPA authorities; "
        "Aura and GRANDPA must use the same scheme."
    ),
    "IncompleteSlhAuthoritySet": (
        "The proposed consensus set does not contain a registered replacement for every current "
        "Aura authority, or its GRANDPA authority is missing. Register the complete current set "
        "before activating the transition."
    ),
    "DuplicateSlhAuthority": (
        "An authority key or economic account is already registered for another authority. "
        "Register each distinct economic account with distinct Aura and GRANDPA keys."
    ),
    "SlhConsensusAlreadyActivated": (
        "A consensus activation is already pending or has taken effect. Wait for the pending "
        "transition, or cancel it before it is signaled if cancellation is still permitted."
    ),
    "SlhAuraSlotNotInFuture": (
        "The requested Aura activation slot is not strictly after the current slot. Choose a "
        "future slot that gives the validators time to observe the transition."
    ),
    "SlhGrandpaSignalNotInFuture": (
        "The requested GRANDPA signal block is not strictly after the current block. Choose a "
        "future block for the authority-set change."
    ),
    "SlhConsensusChangeAlreadySignaled": (
        "The consensus change has already been signaled or enacted and can no longer be "
        "cancelled or replaced. Wait for the scheduled transition to complete."
    ),
    "SlhConsensusAuthorityChangeForbidden": (
        "Legacy authority mutation is forbidden while a post-quantum consensus change is "
        "pending or active. Do not mix legacy authority changes with the PQ rotation."
    ),
    "SlhGrandpaSetIdOverflow": (
        "The next GRANDPA authority-set ID cannot be represented. The transition cannot be "
        "scheduled with the current set ID."
    ),
    "BondsMovingAverageMaxReached": (
        "A subnet owner called `sudo_set_bonds_moving_average` with a value above 975000, the "
        "cap for owner-set values; root is exempt. Lower the `bonds_moving_average` argument or "
        "submit the call as root."
    ),
    "MaxAllowedUIdsLessThanCurrentUIds": (
        "`sudo_set_max_allowed_uids` was given a value below the number of neurons already "
        "registered on the subnet. Compare the `max_allowed_uids` argument against "
        "`SubnetworkN` for that netuid."
    ),
    "MaxAllowedUidsGreaterThanDefaultMaxAllowedUids": (
        "`sudo_set_max_allowed_uids` was given a value above the chain-wide ceiling. Compare "
        "the `max_allowed_uids` argument against the `DefaultMaxAllowedUids` storage value."
    ),
    "MaxAllowedUidsLessThanMinAllowedUids": (
        "`sudo_set_max_allowed_uids` was given a value below the subnet's configured minimum. "
        "Compare the `max_allowed_uids` argument against `MinAllowedUids` for that netuid."
    ),
    "MaxValidatorsLargerThanMaxUIds": (
        "`sudo_set_max_allowed_validators` was given a value exceeding the subnet's UID "
        "capacity. Compare the `max_allowed_validators` argument against `MaxAllowedUids` for "
        "that netuid."
    ),
    "MinAllowedUidsGreaterThanCurrentUids": (
        "`sudo_set_min_allowed_uids` was given a value not strictly below the number of neurons "
        "currently registered on the subnet. Compare the `min_allowed_uids` argument against "
        "`SubnetworkN` for that netuid."
    ),
    "MinAllowedUidsGreaterThanMaxAllowedUids": (
        "`sudo_set_min_allowed_uids` was given a value not strictly below the subnet's maximum "
        "UID capacity. Compare the `min_allowed_uids` argument against `MaxAllowedUids` for "
        "that netuid."
    ),
    "NegativeSigmoidSteepness": (
        "A non-root caller (subnet owner) passed a negative value to "
        "`sudo_set_alpha_sigmoid_steepness`; negative steepness values are reserved for the "
        "root origin. Use a non-negative `steepness` or submit the call as root."
    ),
    "NotPermittedOnRootSubnet": (
        "An admin-utils call that only applies to regular subnets (burn half-life, burn "
        "increase multiplier, owner-cut flags, the subnet emission toggle, or `gamma_enabled`) "
        "was targeted at the root network. Check that the `netuid` argument is not the root "
        "netuid 0."
    ),
    "POWRegistrationDisabled": (
        "This legacy error is retained for older runtimes that disabled PoW registration. "
        "Upgraded runtimes let the subnet owner enable network_pow_registration_allowed; "
        "general registration must also be enabled. Root does not accept PoW registration."
    ),
    "SubnetDoesNotExist": (
        "The admin-utils call targets a netuid with no registered subnet. Verify the `netuid` "
        "argument against `NetworksAdded` (the set of existing subnets) before setting "
        "hyperparameters."
    ),
    "ValueNotInBounds": (
        "An admin-utils argument fell outside its allowed range: `min_burn` must be below "
        "`MinBurnUpperBound` and the subnet's max burn, `max_burn` above `MaxBurnLowerBound` "
        "and the min burn, and `max_epochs_per_block` at least 1. Check the argument against "
        "those bounds."
    ),
}
