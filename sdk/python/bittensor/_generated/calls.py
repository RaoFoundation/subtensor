"""Generated from runtime metadata by codegen. DO NOT EDIT BY HAND.

Regenerate with: python -m codegen <ws-endpoint>
"""
from typing import Any, NamedTuple


class Call(NamedTuple):
    """A composed call target: (module, function, params).

    A typed 3-tuple, so calls are trivially inspectable and testable.
    """

    module: str
    function: str
    params: dict[str, Any]


AccountId32 = Any
AdjustmentDirection = Any
AlphaBalance = Any
Attestation = Any
AttestationPolicy = Any
AttestationProof = Any
BTreeSet = Any
BasketRules = Any
BasketTradePriceReference = Any
BeaconConfigurationPayload = Any
BoundedVec = Any
BridgeRecipient = Any
BridgeRoute = Any
ChainLimits = Any
CommitmentInfo = Any
Confirmations = Any
ConsensusMode = Any
DerivedDescriptor = Any
Descriptor = Any
Destination = Any
Determinism = Any
EpochConsensus = Any
EquivocationProof = Any
FeeParameters = Any
FixedI128 = Any
FixedU128 = Any
GammaBalance = Any
H160 = Any
H256 = Any
KeyCommitment = Any
LendingParams = Any
LongParams = Any
MarketRules = Any
MechId = Any
MultiAddress = Any
NativeAsset = Any
NetUid = Any
OriginCaller = Any
OriginChain = Any
PerU16 = Any
Percent = Any
Permill = Any
PositionId = Any
PqAuthorityId = Any
PqScheme = Any
PrecompileEnum = Any
ProxyType = Any
PulsesPayload = Any
RecoveryTarget = Any
RecycleOrBurnEnum = Any
RegistrationDescriptor = Any
RuntimeCall = Any
SeedStatement = Any
ShortKind = Any
ShortParams = Any
Slot = Any
SpokeAsset = Any
StartTarget = Any
SwapCaps = Any
TaoBalance = Any
TaoRemovalMode = Any
TickIndex = Any
Timepoint = Any
TotalsPolicy = Any
TransactionV3 = Any
TusdBalance = Any
U256 = Any
VersionedOrder = Any
Void = Any
Weight = Any
i16 = int
i64 = int
u128 = int
u16 = int
u32 = int
u64 = int
u8 = int


class System:
    """Call builders for the System pallet."""

    @staticmethod
    def apply_authorized_upgrade(code: 'Any') -> Call:
        "Provide the preimage (runtime binary) `code` for an upgrade that has been authorized.  If the authorization required a version check, this call will ensure the spec name remains unchanged and that the spec version has increased.  Depending on the runtime's `OnSetCode` configuration, this function may directly apply the new `code` in the same block or attempt to schedule the upgrade.  All origins are allowed."
        return Call('System', 'apply_authorized_upgrade', {'code': code})

    @staticmethod
    def authorize_upgrade(code_hash: 'H256') -> Call:
        'Authorize an upgrade to a given `code_hash` for the runtime. The runtime can be supplied later.  This call requires Root origin.'
        return Call('System', 'authorize_upgrade', {'code_hash': code_hash})

    @staticmethod
    def authorize_upgrade_without_checks(code_hash: 'H256') -> Call:
        'Authorize an upgrade to a given `code_hash` for the runtime. The runtime can be supplied later.  WARNING: This authorizes an upgrade that will take place without any safety checks, for example that the spec name remains the same and that the version number increases. Not recommended for normal use. Use `authorize_upgrade` instead.  This call requires Root origin.'
        return Call('System', 'authorize_upgrade_without_checks', {'code_hash': code_hash})

    @staticmethod
    def kill_prefix(prefix: 'Any', subkeys: 'u32') -> Call:
        'Kill all storage items with a key that starts with the given prefix.  **NOTE:** We rely on the Root origin to provide us the number of subkeys under the prefix we are removing to accurately calculate the weight of this function.'
        return Call('System', 'kill_prefix', {'prefix': prefix, 'subkeys': subkeys})

    @staticmethod
    def kill_storage(keys: 'Any') -> Call:
        'Kill some items from storage.'
        return Call('System', 'kill_storage', {'keys': keys})

    @staticmethod
    def remark(remark: 'Any') -> Call:
        'Make some on-chain remark.  Can be executed by every `origin`.'
        return Call('System', 'remark', {'remark': remark})

    @staticmethod
    def remark_with_event(remark: 'Any') -> Call:
        'Make some on-chain remark and emit event.'
        return Call('System', 'remark_with_event', {'remark': remark})

    @staticmethod
    def set_code(code: 'Any') -> Call:
        'Set the new runtime code.'
        return Call('System', 'set_code', {'code': code})

    @staticmethod
    def set_code_without_checks(code: 'Any') -> Call:
        'Set the new runtime code without doing any checks of the given `code`.  Note that runtime upgrades will not run if this is called with a not-increasing spec version!'
        return Call('System', 'set_code_without_checks', {'code': code})

    @staticmethod
    def set_heap_pages(pages: 'u64') -> Call:
        "Set the number of pages in the WebAssembly environment's heap."
        return Call('System', 'set_heap_pages', {'pages': pages})

    @staticmethod
    def set_storage(items: 'Any') -> Call:
        'Set some items of storage.'
        return Call('System', 'set_storage', {'items': items})


class Timestamp:
    """Call builders for the Timestamp pallet."""

    @staticmethod
    def set(now: 'Any') -> Call:
        "Set the current time.  This call should be invoked exactly once per block. It will panic at the finalization phase, if this call hasn't been invoked by that time.  The timestamp should be greater than the previous one by the amount specified by [`Config::MinimumPeriod`].  The dispatch origin for this call must be _None_.  This dispatch class is _Mandatory_ to ensure it gets executed in the block. Be aware that changing the complexity of this call could result exhausting the resources in a block to execute any other calls.  ## Complexity - `O(1)` (Note that implementations of `OnTimestampSet` must also be `O(1)`) - 1 storage read and 1 storage mutation (codec `O(1)` because of `DidUpdate::take` in `on_finalize`) - 1 event handler `on_timestamp_set`. Must be `O(1)`."
        return Call('Timestamp', 'set', {'now': now})


class Grandpa:
    """Call builders for the Grandpa pallet."""

    @staticmethod
    def note_stalled(delay: 'u32', best_finalized_block_number: 'u32') -> Call:
        'Note that the current authority set of the GRANDPA finality gadget has stalled.  This will trigger a forced authority set change at the beginning of the next session, to be enacted `delay` blocks after that. The `delay` should be high enough to safely assume that the block signalling the forced change will not be re-orged e.g. 1000 blocks. The block production rate (which may be slowed down because of finality lagging) should be taken into account when choosing the `delay`. The GRANDPA voters based on the new authority will start voting on top of `best_finalized_block_number` for new finalized blocks. `best_finalized_block_number` should be the highest of the latest finalized block of all validators of the new authority set.  Only callable by root.'
        return Call('Grandpa', 'note_stalled', {'delay': delay, 'best_finalized_block_number': best_finalized_block_number})

    @staticmethod
    def report_equivocation(equivocation_proof: 'EquivocationProof', key_owner_proof: 'Void') -> Call:
        'Report voter equivocation/misbehavior. This method will verify the equivocation proof and validate the given key ownership proof against the extracted offender. If both are valid, the offence will be reported.'
        return Call('Grandpa', 'report_equivocation', {'equivocation_proof': equivocation_proof, 'key_owner_proof': key_owner_proof})

    @staticmethod
    def report_equivocation_unsigned(equivocation_proof: 'EquivocationProof', key_owner_proof: 'Void') -> Call:
        'Report voter equivocation/misbehavior. This method will verify the equivocation proof and validate the given key ownership proof against the extracted offender. If both are valid, the offence will be reported.  This extrinsic must be called unsigned and it is expected that only block authors will call it (validated in `ValidateUnsigned`), as such if the block author is defined it will be defined as the equivocation reporter.'
        return Call('Grandpa', 'report_equivocation_unsigned', {'equivocation_proof': equivocation_proof, 'key_owner_proof': key_owner_proof})


class Balances:
    """Call builders for the Balances pallet."""

    @staticmethod
    def burn(value: 'Any', keep_alive: 'bool') -> Call:
        "Burn the specified liquid free balance from the origin account.  If the origin's account ends up below the existential deposit as a result of the burn and `keep_alive` is false, the account will be reaped.  Unlike sending funds to a _burn_ address, which merely makes the funds inaccessible, this `burn` operation will reduce total issuance by the amount _burned_."
        return Call('Balances', 'burn', {'value': value, 'keep_alive': keep_alive})

    @staticmethod
    def force_adjust_total_issuance(direction: 'AdjustmentDirection', delta: 'Any') -> Call:
        'Adjust the total issuance in a saturating way.  Can only be called by root and always needs a positive `delta`.  # Example'
        return Call('Balances', 'force_adjust_total_issuance', {'direction': direction, 'delta': delta})

    @staticmethod
    def force_set_balance(who: 'MultiAddress', new_free: 'Any') -> Call:
        'Set the regular balance of a given account.  The dispatch origin for this call is `root`.'
        return Call('Balances', 'force_set_balance', {'who': who, 'new_free': new_free})

    @staticmethod
    def force_transfer(source: 'MultiAddress', dest: 'MultiAddress', value: 'Any') -> Call:
        'Exactly as `transfer_allow_death`, except the origin must be root and the source account may be specified.'
        return Call('Balances', 'force_transfer', {'source': source, 'dest': dest, 'value': value})

    @staticmethod
    def force_unreserve(who: 'MultiAddress', amount: 'TaoBalance') -> Call:
        'Unreserve some balance from a user by force.  Can only be called by ROOT.'
        return Call('Balances', 'force_unreserve', {'who': who, 'amount': amount})

    @staticmethod
    def transfer_all(dest: 'MultiAddress', keep_alive: 'bool') -> Call:
        'Transfer the entire transferable balance from the caller account.  NOTE: This function only attempts to transfer _transferable_ balances. This means that any locked, reserved, or existential deposits (when `keep_alive` is `true`), will not be transferred by this function. To ensure that this function results in a killed account, you might need to prepare the account by removing any reference counters, storage deposits, etc...  The dispatch origin of this call must be Signed.  - `dest`: The recipient of the transfer. - `keep_alive`: A boolean to determine if the `transfer_all` operation should send all of the funds the account has, causing the sender account to be killed (false), or transfer everything except at least the existential deposit, which will guarantee to keep the sender account alive (true).'
        return Call('Balances', 'transfer_all', {'dest': dest, 'keep_alive': keep_alive})

    @staticmethod
    def transfer_allow_death(dest: 'MultiAddress', value: 'Any') -> Call:
        "Transfer some liquid free balance to another account.  `transfer_allow_death` will set the `FreeBalance` of the sender and receiver. If the sender's account is below the existential deposit as a result of the transfer, the account will be reaped.  The dispatch origin for this call must be `Signed` by the transactor."
        return Call('Balances', 'transfer_allow_death', {'dest': dest, 'value': value})

    @staticmethod
    def transfer_keep_alive(dest: 'MultiAddress', value: 'Any') -> Call:
        'Same as the [`transfer_allow_death`] call, but with a check that the transfer will not kill the origin account.  99% of the time you want [`transfer_allow_death`] instead.  [`transfer_allow_death`]: struct.Pallet.html#method.transfer'
        return Call('Balances', 'transfer_keep_alive', {'dest': dest, 'value': value})

    @staticmethod
    def upgrade_accounts(who: 'Any') -> Call:
        'Upgrade a specified account.  - `origin`: Must be `Signed`. - `who`: The account to be upgraded.  This will waive the transaction fee if at least all but 10% of the accounts needed to be upgraded. (We let some not have to be upgraded just in order to allow for the possibility of churn).'
        return Call('Balances', 'upgrade_accounts', {'who': who})


class SubtensorModule:
    """Call builders for the SubtensorModule pallet."""

    @staticmethod
    def add_collateral(netuid: 'NetUid', hotkey: 'AccountId32', alpha: 'AlphaBalance', limit_price: 'TaoBalance') -> Call:
        "Locks additional miner collateral (in alpha) on the signer's own hotkey.  Prefers free alpha already staked on that `(hotkey, coldkey)` position and only buys the shortfall with TAO. Used to top up registration collateral voluntarily — for example to meet a validator-published per-machine requirement on resource subnets. The lock is released back through earned emission exactly like registration collateral (it is the same lock), keeps the existing drain-ratio snapshot, and is credited against the collateral requirement on re-registration.  # Arguments * `origin`: Signed by the coldkey that owns `hotkey`. * `netuid`: The subnet to lock collateral on. * `hotkey`: The miner hotkey the collateral attaches to. * `alpha`: Alpha of collateral to add. Fully covered by free stake when possible; otherwise the unpaid remainder is bought with TAO (that remainder must meet the staking minimum). * `limit_price`: Worst alpha price (RAO per alpha) accepted for any TAO→alpha buy of the shortfall. Fill-or-kill: the buy fails with `SlippageTooHigh` instead of executing above this price. Pass the current spot (or spot × (1 + tolerance)) — never the swap max.  # Errors * `RegistrationNotPermittedOnRootSubnet`: `netuid` is the root network. * `SubnetNotExists`: The subnet does not exist. * `HotKeyAccountNotExists`: The hotkey account does not exist. * `NonAssociatedColdKey`: The signer does not own `hotkey`. * `AmountTooLow`: `alpha` is zero, or the buy remainder is below the minimum stake. * `NotEnoughBalanceToStake`: The coldkey cannot cover the buy remainder. * `SlippageTooHigh`: The shortfall buy would clear above `limit_price`.  # Events Emits `CollateralLocked` on success."
        return Call('SubtensorModule', 'add_collateral', {'netuid': netuid, 'hotkey': hotkey, 'alpha': alpha, 'limit_price': limit_price})

    @staticmethod
    def add_stake(hotkey: 'AccountId32', netuid: 'NetUid', amount_staked: 'TaoBalance') -> Call:
        "Adds stake to a hotkey. The call is made from a coldkey account. This delegates stake to the hotkey.  # Note The coldkey account may own the hotkey, in which case they are delegating to themselves.  # Arguments * `origin`: The signature of the caller's coldkey.  * `hotkey`: The associated hotkey account.  * `netuid`: Subnetwork UID.  * `amount_staked`: The amount of stake to be added to the hotkey staking account.  # Events * `StakeAdded`: On the successfully adding stake to a global account.  # Errors * `NotEnoughBalanceToStake`: Not enough balance on the coldkey to add onto the global account.  * `NonAssociatedColdKey`: The calling coldkey is not associated with this hotkey.  * `BalanceWithdrawalError`: Errors stemming from transaction pallet."
        return Call('SubtensorModule', 'add_stake', {'hotkey': hotkey, 'netuid': netuid, 'amount_staked': amount_staked})

    @staticmethod
    def add_stake_and_lock(hotkey: 'AccountId32', netuid: 'NetUid', amount_staked: 'TaoBalance', limit_price: 'Any', allow_partial: 'bool') -> Call:
        'Atomically stakes TAO onto `hotkey` on a non-root subnet (with optional price limit and partial fill) and locks 100% of the newly bought alpha under the existing conviction lock system, earning `FlowLockBonusBps` on the actual TAO swapped.'
        return Call('SubtensorModule', 'add_stake_and_lock', {'hotkey': hotkey, 'netuid': netuid, 'amount_staked': amount_staked, 'limit_price': limit_price, 'allow_partial': allow_partial})

    @staticmethod
    def add_stake_burn(hotkey: 'AccountId32', netuid: 'NetUid', amount: 'TaoBalance', limit: 'Any') -> Call:
        'The extrinsic is a combination of add_stake(add_stake_limit) and burn_alpha. We buy alpha token first and immediately burn the acquired amount of alpha (aka Subnet buyback).'
        return Call('SubtensorModule', 'add_stake_burn', {'hotkey': hotkey, 'netuid': netuid, 'amount': amount, 'limit': limit})

    @staticmethod
    def add_stake_limit(hotkey: 'AccountId32', netuid: 'NetUid', amount_staked: 'TaoBalance', limit_price: 'TaoBalance', allow_partial: 'bool') -> Call:
        "Adds stake to a hotkey on a subnet with a price limit. This extrinsic allows to specify the limit price for alpha token at which or better (lower) the staking should execute.  In case if slippage occurs and the price shall move beyond the limit price, the staking order may execute only partially or not execute at all.  # Arguments * `origin`: The signature of the caller's coldkey.  * `hotkey`: The associated hotkey account.  * `netuid`: Subnetwork UID.  * `amount_staked`: The amount of stake to be added to the hotkey staking account.  * `limit_price`: The limit price expressed in units of RAO per one Alpha.  * `allow_partial`: Allows partial execution of the amount. If set to false, this becomes fill or kill type of order.  # Events * `StakeAdded`: On the successfully adding stake to a global account.  # Errors * `NotEnoughBalanceToStake`: Not enough balance on the coldkey to add onto the global account.  * `NonAssociatedColdKey`: The calling coldkey is not associated with this hotkey.  * `BalanceWithdrawalError`: Errors stemming from transaction pallet."
        return Call('SubtensorModule', 'add_stake_limit', {'hotkey': hotkey, 'netuid': netuid, 'amount_staked': amount_staked, 'limit_price': limit_price, 'allow_partial': allow_partial})

    @staticmethod
    def allow_coldkey_swap_from(source_coldkey: 'Any') -> Call:
        'Grants or revokes one-shot permission for `source_coldkey` to merge into the caller via `swap_coldkey`. Required only when the destination already exists on chain; fresh unused destinations still accept `swap_coldkey` in a single call.'
        return Call('SubtensorModule', 'allow_coldkey_swap_from', {'source_coldkey': source_coldkey})

    @staticmethod
    def announce_coldkey_swap(new_coldkey_hash: 'H256') -> Call:
        'Announced coldkey swaps are closed to new announcements.  # Note This function is deprecated; please migrate to `swap_coldkey`. Announcements made before it closed can still be executed, disputed or cleared.'
        return Call('SubtensorModule', 'announce_coldkey_swap', {'new_coldkey_hash': new_coldkey_hash})

    @staticmethod
    def announce_coldkey_swap_v2(new_coldkey: 'AccountId32') -> Call:
        'Announced coldkey swaps are closed to new announcements.  # Note This function is deprecated; please migrate to `swap_coldkey`. Announcements made before it closed can still be executed, disputed or cleared.'
        return Call('SubtensorModule', 'announce_coldkey_swap_v2', {'new_coldkey': new_coldkey})

    @staticmethod
    def associate_evm_key(netuid: 'NetUid', evm_key: 'H160', block_number: 'u64', signature: 'Any') -> Call:
        'Attempts to associate a hotkey with an EVM key.  The signature will be checked to see if the recovered public key matches the `evm_key` provided.  The EVM key is expected to sign the message according to this formula to produce the signature: ```text keccak_256(hotkey ++ keccak_256(block_number)) ```  # Arguments * `origin`: The origin of the transaction, which must be signed by the `hotkey`. * `netuid`: The netuid that the `hotkey` belongs to. * `evm_key`: The EVM key to associate with the `hotkey`. * `block_number`: The block number used in the `signature`. * `signature`: A signed message by the `evm_key` containing the `hotkey` and the hashed `block_number`.  # Errors * `BadOrigin`: The transaction is not signed. * `SubnetNotExists`: The subnet identified by `netuid` does not exist. * `NonAssociatedColdKey`: The hotkey is not associated with a coldkey. * `HotKeyNotRegisteredInSubNet`: The hotkey is not registered on the subnet identified by `netuid`. * `EvmKeyAssociateRateLimitExceeded`: The association rate limit has not elapsed since the last association. * `InvalidIdentity`: The public key cannot be recovered from the signature. * `UnableToRecoverPublicKey`: The recovered public key cannot be parsed. * `InvalidRecoveredPublicKey`: The EVM key recovered from the signature does not match the given `evm_key`. * `EvmKeyAssociationLimitExceeded`: The EVM key is already associated with the maximum number of UIDs.  # Events May emit a `EvmKeyAssociated` event on success'
        return Call('SubtensorModule', 'associate_evm_key', {'netuid': netuid, 'evm_key': evm_key, 'block_number': block_number, 'signature': signature})

    @staticmethod
    def associate_pq_evm_key(netuid: 'NetUid', hotkey: 'AccountId32', evm_key: 'H160') -> Call:
        "Associate a migrated H160 with its registered validator hotkey. The hotkey and the H160's mapped account must approve a two-of-two multisig. A shared hotkey and mapped account may sign directly."
        return Call('SubtensorModule', 'associate_pq_evm_key', {'netuid': netuid, 'hotkey': hotkey, 'evm_key': evm_key})

    @staticmethod
    def batch_commit_weights(netuids: 'Any', commit_hashes: 'Any') -> Call:
        'Allows a hotkey to commit weight hashes for multiple netuids as a batch.  # Arguments * `origin`: The caller, a hotkey who wishes to set their weights.  * `netuids`: The network uids we are setting these weights on.  * `commit_hashes`: The commit hashes to commit.  # Events * `WeightsSet`: On successfully setting the weights on chain. * `BatchWeightsCompleted`: On success of the batch. * `BatchCompletedWithErrors`: On failure of any of the weights in the batch. * `BatchWeightItemFailed`: On failure for each failed item in the batch.'
        return Call('SubtensorModule', 'batch_commit_weights', {'netuids': netuids, 'commit_hashes': commit_hashes})

    @staticmethod
    def batch_reveal_weights(netuid: 'NetUid', uids_list: 'Any', values_list: 'Any', salts_list: 'Any', version_keys: 'Any') -> Call:
        'The implementation for batch revealing committed weights.  # Arguments * `origin`: The signature of the revealing hotkey.  * `netuid`: The u16 network identifier.  * `uids_list`: A list of uids for each set of weights being revealed.  * `values_list`: A list of values for each set of weights being revealed.  * `salts_list`: A list of salts used to generate the commit hashes.  * `version_keys`: A list of network version keys.  # Errors * `CommitRevealDisabled`: Attempting to reveal weights when the commit-reveal mechanism is disabled.  * `NoWeightsCommitFound`: Attempting to reveal weights without an existing commit.  * `ExpiredWeightCommit`: Attempting to reveal a weight commit that has expired.  * `RevealTooEarly`: Attempting to reveal weights outside the valid reveal period.  * `InvalidRevealCommitHashNotMatch`: The revealed hash does not match any committed hash.  * `InvalidInputLengths`: The input vectors are of mismatched lengths.'
        return Call('SubtensorModule', 'batch_reveal_weights', {'netuid': netuid, 'uids_list': uids_list, 'values_list': values_list, 'salts_list': salts_list, 'version_keys': version_keys})

    @staticmethod
    def batch_set_weights(netuids: 'Any', weights: 'Any', version_keys: 'Any') -> Call:
        'Allows a hotkey to set weights for multiple netuids as a batch.  # Arguments * `origin`: The caller, a hotkey who wishes to set their weights.  * `netuids`: The network uids we are setting these weights on.  * `weights`: The weights to set for each network. [(uid, weight), ...].  * `version_keys`: The network version keys to check if the validator is up to date.  # Events * `WeightsSet`: On successfully setting the weights on chain. * `BatchWeightsCompleted`: On success of the batch. * `BatchCompletedWithErrors`: On failure of any of the weights in the batch. * `BatchWeightItemFailed`: On failure for each failed item in the batch.'
        return Call('SubtensorModule', 'batch_set_weights', {'netuids': netuids, 'weights': weights, 'version_keys': version_keys})

    @staticmethod
    def burn_alpha(hotkey: 'AccountId32', amount: 'AlphaBalance', netuid: 'NetUid') -> Call:
        'Burns alpha from a cold/hot key pair without reducing `AlphaOut`  # Arguments * `origin`: The origin of the call (must be signed by the coldkey) * `hotkey`: The hotkey account * `amount`: The amount of alpha to burn * `netuid`: The subnet ID  # Events Emits a `TokensBurned` event on success.'
        return Call('SubtensorModule', 'burn_alpha', {'hotkey': hotkey, 'amount': amount, 'netuid': netuid})

    @staticmethod
    def burned_register(netuid: 'NetUid', hotkey: 'AccountId32') -> Call:
        'User register a new subnetwork via burning token'
        return Call('SubtensorModule', 'burned_register', {'netuid': netuid, 'hotkey': hotkey})

    @staticmethod
    def claim_root(subnets: 'BTreeSet') -> Call:
        "Claims the root emissions for a coldkey across every validator it root-stakes to.  Redemption is fund-level: for each validator, the staker's accrued entitlement is paid as their pro-rata fraction of the basket's full-liquidation NAV and staked on root. The corresponding alpha fraction is sold; any concavity surplus over the NAV-priced entitlement remains in the basket as root TAO for the other holders. The `subnets` argument is retained for call-data compatibility with pre-basket clients; it is ignored — baskets have no per-subnet claim selection.  Prefer [`Pallet::claim_root_with_hotkey`] to claim a single validator.  Dust rows are not sold (see [`Pallet::claim_root_with_hotkey`]); the claimant's slice of them stays in the fund. A claim that is admitted and then fails is charged the work it did, not the declared envelope; a claim refused at admission keeps the envelope.  # Arguments * `origin`: The signature of the caller's coldkey. * `subnets`: Ignored. Kept so old clients' encoded call data still decodes.  # Events * `RootClaimed`: On successfully claiming the root emissions for a coldkey. * `BasketClaimDustSkipped`: Per fund whose dust rows were left unsold.  # Errors * `RootClaimTooHeavy`: More hotkeys or fund rows than one claim may walk."
        return Call('SubtensorModule', 'claim_root', {'subnets': subnets})

    @staticmethod
    def claim_root_with_hotkey(hotkey: 'AccountId32') -> Call:
        "Claims the root emissions for a coldkey on one validator hotkey.  Redemption is fund-level for that validator: the staker's accrued entitlement is paid as their pro-rata fraction of the basket's full-liquidation NAV and staked on root. The corresponding alpha fraction is sold; any concavity surplus over the NAV-priced entitlement remains in the basket as root TAO for the other holders. Other validators' accrued yield is left untouched.  Dust rows are not sold: a fund row worth less than `min(BasketClaimRowDustCapTao, BasketClaimRowDustBps × anchored NAV)`, or one whose slice for this claimant is worth less than `BasketClaimSliceDustTao`, is skipped when that slice is also worth at most `BasketClaimForfeitCapTao` (all at the anchored mark, which decides dust only). The claim burns the full entitlement, so the claimant's slice of a skipped row — never more than the cap at the anchored mark — is left to the remaining holders (`BasketClaimDustSkipped` reports it). A claim that is admitted and then fails is charged the work it did, not the declared envelope; a claim refused at admission keeps the envelope.  The declared weight follows the fund: it is sized from the validator's stored basket rows and queued dividend credits ([`Pallet::root_claim_hotkey_declared_weight_for`]), up to a fund of [`crate::MAX_ROOT_CLAIM_HOTKEY_WORK`] claim units. A batch or proxy computes it before any inner call runs, so a claim is refused when a `swap_basket` buy or a hotkey swap gave the same fund a new row earlier in the same transaction. Send that claim in a later transaction.  # Arguments * `origin`: The signature of the caller's coldkey. * `hotkey`: The validator whose basket entitlement to redeem.  # Events * `RootClaimed`: On successfully claiming the root emissions for this coldkey+hotkey. * `BasketClaimDustSkipped`: When the claim left dust rows unsold.  # Errors * `RootClaimTooHeavy`: The fund has more rows (stored, or to be opened by queued credits) than one claim may walk, or it got a new row from a trade or a hotkey swap earlier in the same transaction."
        return Call('SubtensorModule', 'claim_root_with_hotkey', {'hotkey': hotkey})

    @staticmethod
    def clear_coldkey_swap_announcement() -> Call:
        'Clears a coldkey swap announcement after the reannouncement delay if it has not been disputed.  The `ColdkeySwapCleared` event is emitted on successful clear.'
        return Call('SubtensorModule', 'clear_coldkey_swap_announcement', {})

    @staticmethod
    def close_gamma_deposit(hotkey: 'AccountId32', netuid: 'NetUid') -> Call:
        "Closes the signer's empty gamma deposit at `hotkey`, releasing the hotkey."
        return Call('SubtensorModule', 'close_gamma_deposit', {'hotkey': hotkey, 'netuid': netuid})

    @staticmethod
    def commit_crv3_mechanism_weights(netuid: 'NetUid', mecid: 'MechId', commit: 'BoundedVec', reveal_round: 'u64') -> Call:
        'Used to commit encrypted commit-reveal v3 weight values to later be revealed for mechanisms.  # Arguments * `origin`: The committing hotkey.  * `netuid`: The u16 network identifier.  * `mecid`: The u8 mechanism identifier.  * `commit`: The encrypted compressed commit. The steps for this are: 1. Instantiate [`WeightsTlockPayload`] 2. Serialize it using the `parity_scale_codec::Encode` trait 3. Encrypt it following the steps (here)[https://github.com/ideal-lab5/tle/blob/f8e6019f0fb02c380ebfa6b30efb61786dede07b/timelock/src/tlock.rs#L283-L336] to produce a [`TLECiphertext<TinyBLS381>`] type. 4. Serialize and compress using the `ark-serialize` `CanonicalSerialize` trait.  * `reveal_round`: The drand reveal round which will be avaliable during epoch `n+1` from the current epoch.  # Errors * `CommitRevealV3Disabled`: Attempting to commit when the commit-reveal mechanism is disabled.  * `TooManyUnrevealedCommits`: Attempting to commit when the user has more than the allowed limit of unrevealed commits.'
        return Call('SubtensorModule', 'commit_crv3_mechanism_weights', {'netuid': netuid, 'mecid': mecid, 'commit': commit, 'reveal_round': reveal_round})

    @staticmethod
    def commit_mechanism_weights(netuid: 'NetUid', mecid: 'MechId', commit_hash: 'H256') -> Call:
        'Used to commit a hash of your weight values to later be revealed for mechanisms.  # Arguments * `origin`: The signature of the committing hotkey.  * `netuid`: The u16 network identifier.  * `mecid`: The u8 mechanism identifier.  * `commit_hash`: The hash representing the committed weights.  # Errors * `CommitRevealDisabled`: Attempting to commit when the commit-reveal mechanism is disabled.  * `TooManyUnrevealedCommits`: Attempting to commit when the user has more than the allowed limit of unrevealed commits.'
        return Call('SubtensorModule', 'commit_mechanism_weights', {'netuid': netuid, 'mecid': mecid, 'commit_hash': commit_hash})

    @staticmethod
    def commit_mechanism_weights_for(netuid: 'NetUid', mecid: 'MechId', hotkey: 'AccountId32', commit_hash: 'H256') -> Call:
        'Commits a weight hash for the validator through its mechanism delegate.'
        return Call('SubtensorModule', 'commit_mechanism_weights_for', {'netuid': netuid, 'mecid': mecid, 'hotkey': hotkey, 'commit_hash': commit_hash})

    @staticmethod
    def commit_timelocked_mechanism_weights(netuid: 'NetUid', mecid: 'MechId', commit: 'BoundedVec', reveal_round: 'u64', commit_reveal_version: 'u16') -> Call:
        'Used to commit timelock encrypted commit-reveal weight values to later be revealed for a mechanism.  # Arguments * `origin`: The committing hotkey.  * `netuid`: The u16 network identifier.  * `mecid`: The u8 mechanism identifier.  * `commit`: The encrypted compressed commit. The steps for this are: 1. Instantiate [`WeightsTlockPayload`] 2. Serialize it using the `parity_scale_codec::Encode` trait 3. Encrypt it following the steps (here)[https://github.com/ideal-lab5/tle/blob/f8e6019f0fb02c380ebfa6b30efb61786dede07b/timelock/src/tlock.rs#L283-L336] to produce a [`TLECiphertext<TinyBLS381>`] type. 4. Serialize and compress using the `ark-serialize` `CanonicalSerialize` trait.  * `reveal_round`: The drand reveal round which will be avaliable during epoch `n+1` from the current epoch.  * `commit_reveal_version`: The client (bittensor-drand) version.'
        return Call('SubtensorModule', 'commit_timelocked_mechanism_weights', {'netuid': netuid, 'mecid': mecid, 'commit': commit, 'reveal_round': reveal_round, 'commit_reveal_version': commit_reveal_version})

    @staticmethod
    def commit_timelocked_mechanism_weights_for(netuid: 'NetUid', mecid: 'MechId', hotkey: 'AccountId32', commit: 'BoundedVec', reveal_round: 'u64', commit_reveal_version: 'u16') -> Call:
        'Commits timelocked weights for a validator through its mechanism delegate.'
        return Call('SubtensorModule', 'commit_timelocked_mechanism_weights_for', {'netuid': netuid, 'mecid': mecid, 'hotkey': hotkey, 'commit': commit, 'reveal_round': reveal_round, 'commit_reveal_version': commit_reveal_version})

    @staticmethod
    def commit_timelocked_weights(netuid: 'NetUid', commit: 'BoundedVec', reveal_round: 'u64', commit_reveal_version: 'u16') -> Call:
        'Used to commit timelock encrypted commit-reveal weight values to later be revealed.  # Arguments * `origin`: The committing hotkey.  * `netuid`: The u16 network identifier.  * `commit`: The encrypted compressed commit. The steps for this are: 1. Instantiate [`WeightsTlockPayload`] 2. Serialize it using the `parity_scale_codec::Encode` trait 3. Encrypt it following the steps (here)[https://github.com/ideal-lab5/tle/blob/f8e6019f0fb02c380ebfa6b30efb61786dede07b/timelock/src/tlock.rs#L283-L336] to produce a [`TLECiphertext<TinyBLS381>`] type. 4. Serialize and compress using the `ark-serialize` `CanonicalSerialize` trait.  * `reveal_round`: The drand reveal round which will be avaliable during epoch `n+1` from the current epoch.  * `commit_reveal_version`: The client (bittensor-drand) version.'
        return Call('SubtensorModule', 'commit_timelocked_weights', {'netuid': netuid, 'commit': commit, 'reveal_round': reveal_round, 'commit_reveal_version': commit_reveal_version})

    @staticmethod
    def commit_weights(netuid: 'NetUid', commit_hash: 'H256') -> Call:
        'Used to commit a hash of your weight values to later be revealed.  # Arguments * `origin`: The signature of the committing hotkey.  * `netuid`: The u16 network identifier.  * `commit_hash`: The hash representing the committed weights.  # Errors * `CommitRevealDisabled`: Attempting to commit when the commit-reveal mechanism is disabled.  * `TooManyUnrevealedCommits`: Attempting to commit when the user has more than the allowed limit of unrevealed commits.'
        return Call('SubtensorModule', 'commit_weights', {'netuid': netuid, 'commit_hash': commit_hash})

    @staticmethod
    def decrease_take(hotkey: 'AccountId32', take: 'PerU16') -> Call:
        "Allows delegates to decrease its take value.  # Arguments * `origin`: The signature of the caller's coldkey.  * `hotkey`: The hotkey we are delegating (must be owned by the coldkey).  * `netuid`: Subnet ID to decrease take for.  * `take`: The new stake proportion that this hotkey takes from delegations. The new value can be between 0 and 11_796 parts and should be strictly lower than the previous value. If T is the new value (rational number), the the parameter is calculated as [65535 * T]. For example, 1% would be [0.01 * 65535] = [655.35] = 655  # Events * `TakeDecreased`: On successfully setting a decreased take for this hotkey.  # Errors * `NotRegistered`: The hotkey we are delegating is not registered on the network.  * `NonAssociatedColdKey`: The hotkey we are delegating is not owned by the calling coldkey.  * `DelegateTakeTooLow`: The delegate is setting a take which is not lower than the previous."
        return Call('SubtensorModule', 'decrease_take', {'hotkey': hotkey, 'take': take})

    @staticmethod
    def deposit_gamma(hotkey: 'AccountId32', netuid: 'NetUid', amount: 'GammaBalance', daily_spend_cap: 'Any') -> Call:
        "Moves up to `amount` gamma from the signer's balance on `netuid` to its deposit at `hotkey`, which must have `daily_spend_cap` when it is given, or opens with it, `None` being no cap. The amount is the whole balance, or at least 0.1 gamma leaving at least as much."
        return Call('SubtensorModule', 'deposit_gamma', {'hotkey': hotkey, 'netuid': netuid, 'amount': amount, 'daily_spend_cap': daily_spend_cap})

    @staticmethod
    def disable_voting_power_tracking(netuid: 'NetUid') -> Call:
        'Schedules disabling of voting power tracking for a subnet.  This function can be called by the subnet owner or root. Voting power tracking will continue for 14 days (grace period) after this call, then automatically disable and clear all VotingPower entries for the subnet.  # Arguments * `origin`: The origin of the call, must be subnet owner or root. * `netuid`: The subnet to schedule disabling voting power tracking for.  # Errors * `SubnetNotExist`: If the subnet does not exist. * `NotSubnetOwner`: If the caller is not the subnet owner or root. * `VotingPowerTrackingNotEnabled`: If voting power tracking is not enabled.'
        return Call('SubtensorModule', 'disable_voting_power_tracking', {'netuid': netuid})

    @staticmethod
    def disassociate_hotkey(hotkey: 'AccountId32') -> Call:
        'Releases a hotkey the signer owns so any coldkey can associate it. The reverse of `try_associate_hotkey`, refused while anything still refers to the hotkey: stake, a registration, children, take, a root fund or claim, an auto-stake route, swap lineage, voting power, a lease payout, a gamma deposit, a service, collateral or a lock.'
        return Call('SubtensorModule', 'disassociate_hotkey', {'hotkey': hotkey})

    @staticmethod
    def dispute_coldkey_swap() -> Call:
        'Dispute a coldkey swap.  This will prevent any further actions on the coldkey swap until triumvirate step in to resolve the issue.  * `coldkey`: The coldkey to dispute the swap for.'
        return Call('SubtensorModule', 'dispute_coldkey_swap', {})

    @staticmethod
    def dissolve_network(coldkey: 'AccountId32', netuid: 'NetUid') -> Call:
        "Remove a user's subnetwork The caller must be the owner of the network"
        return Call('SubtensorModule', 'dissolve_network', {'coldkey': coldkey, 'netuid': netuid})

    @staticmethod
    def enable_voting_power_tracking(netuid: 'NetUid') -> Call:
        'Enables voting power tracking for a subnet.  This function can be called by the subnet owner or root. When enabled, voting power EMA is updated every epoch for all validators. Voting power starts at 0 and increases over epochs.  # Arguments * `origin`: The origin of the call, must be subnet owner or root. * `netuid`: The subnet to enable voting power tracking for.  # Errors * `SubnetNotExist`: If the subnet does not exist. * `NotSubnetOwner`: If the caller is not the subnet owner or root.'
        return Call('SubtensorModule', 'enable_voting_power_tracking', {'netuid': netuid})

    @staticmethod
    def feed_tao_usd_price(price: 'u64') -> Call:
        'Feeds the TAO/USD price in gamma units (10^9 per US dollar) per TAO, at most once per block. Signed by the oracle, which pays no fee when the feed succeeds.'
        return Call('SubtensorModule', 'feed_tao_usd_price', {'price': price})

    @staticmethod
    def increase_take(hotkey: 'AccountId32', take: 'PerU16') -> Call:
        "Allows delegates to increase its take value. This call is rate-limited.  # Arguments * `origin`: The signature of the caller's coldkey.  * `hotkey`: The hotkey we are delegating (must be owned by the coldkey).  * `take`: The new stake proportion that this hotkey takes from delegations. The new value can be between 0 and 11_796 parts and should be strictly greater than the previous value. T is the new value (rational number), the the parameter is calculated as [65535 * T]. For example, 1% would be [0.01 * 65535] = [655.35] = 655  # Events * `TakeIncreased`: On successfully setting a increased take for this hotkey.  # Errors * `NotRegistered`: The hotkey we are delegating is not registered on the network.  * `NonAssociatedColdKey`: The hotkey we are delegating is not owned by the calling coldkey.  * `DelegateTakeTooHigh`: The delegate is setting a take which is not greater than the previous."
        return Call('SubtensorModule', 'increase_take', {'hotkey': hotkey, 'take': take})

    @staticmethod
    def lock_stake(hotkey: 'AccountId32', netuid: 'NetUid', amount: 'AlphaBalance') -> Call:
        "Locks stake on a subnet to a specific hotkey, building conviction over time.  If no lock exists for (coldkey, subnet), a new one is created. If a lock exists, the destination hotkey must match the existing lock's hotkey. Top-up adds to the locked amount after rolling the lock state forward.  # Arguments * `origin`: Must be signed by the coldkey. * `hotkey`: The hotkey to lock stake to. * `netuid`: The subnet on which to lock. * `amount`: The alpha amount to lock."
        return Call('SubtensorModule', 'lock_stake', {'hotkey': hotkey, 'netuid': netuid, 'amount': amount})

    @staticmethod
    def mint_gamma(hotkey: 'AccountId32', netuid: 'NetUid', amount: 'TaoBalance', min_amount_out: 'GammaBalance', daily_spend_cap: 'Any') -> Call:
        "Buys alpha on `netuid` with `amount` TAO, burns it, and credits its gamma to the signer's deposit at `hotkey`, which must have `daily_spend_cap` when it is given, or opens with it, `None` being no cap. Fails below `min_amount_out` gamma."
        return Call('SubtensorModule', 'mint_gamma', {'hotkey': hotkey, 'netuid': netuid, 'amount': amount, 'min_amount_out': min_amount_out, 'daily_spend_cap': daily_spend_cap})

    @staticmethod
    def mint_gamma_with_stake(origin_hotkey: 'AccountId32', destination_hotkey: 'AccountId32', netuid: 'NetUid', alpha_amount: 'AlphaBalance', min_amount_out: 'GammaBalance', daily_spend_cap: 'Any') -> Call:
        "Burns up to `alpha_amount` of the signer's stake on `origin_hotkey`, as `burn_alpha` does, and credits its gamma to the signer's deposit at `destination_hotkey`, which must have `daily_spend_cap` when it is given, or opens with it, `None` being no cap. Fails below `min_amount_out` gamma."
        return Call('SubtensorModule', 'mint_gamma_with_stake', {'origin_hotkey': origin_hotkey, 'destination_hotkey': destination_hotkey, 'netuid': netuid, 'alpha_amount': alpha_amount, 'min_amount_out': min_amount_out, 'daily_spend_cap': daily_spend_cap})

    @staticmethod
    def move_gamma(origin_hotkey: 'AccountId32', destination_hotkey: 'AccountId32', netuid: 'NetUid', amount: 'GammaBalance') -> Call:
        "Moves up to `amount` gamma from the signer's deposit at `origin_hotkey` to `destination_hotkey`: the whole balance, or at least 0.1 gamma leaving at least as much. A move that empties the origin closes it. A destination that has a deposit must have a daily spend cap no looser than the origin's."
        return Call('SubtensorModule', 'move_gamma', {'origin_hotkey': origin_hotkey, 'destination_hotkey': destination_hotkey, 'netuid': netuid, 'amount': amount})

    @staticmethod
    def move_lock(destination_hotkey: 'AccountId32', netuid: 'NetUid') -> Call:
        'Moves an existing lock for a coldkey on a subnet from one hotkey to another.  The lock is rolled forward to the current block before switching the associated hotkey, preserving the decayed locked mass. The conviction is reset to zero.  # Arguments * `origin`: Must be signed by the coldkey that owns the lock. * `destination_hotkey`: The hotkey the lock should target after the move. * `netuid`: The subnet on which the lock exists. # Errors * `Error::<T>::NoExistingLock`: If no lock exists for the given coldkey and subnet.'
        return Call('SubtensorModule', 'move_lock', {'destination_hotkey': destination_hotkey, 'netuid': netuid})

    @staticmethod
    def move_stake(origin_hotkey: 'AccountId32', destination_hotkey: 'AccountId32', origin_netuid: 'NetUid', destination_netuid: 'NetUid', alpha_amount: 'AlphaBalance') -> Call:
        "The implementation for the extrinsic move_stake: Moves specified amount of stake from a hotkey to another across subnets.  # Arguments * `origin`: The signature of the caller's coldkey.  * `origin_hotkey`: The hotkey account to move stake from.  * `destination_hotkey`: The hotkey account to move stake to.  * `origin_netuid`: The subnet ID to move stake from.  * `destination_netuid`: The subnet ID to move stake to.  * `alpha_amount`: The alpha stake amount to move. `AlphaBalance::MAX` means the live origin position at execution (so a preceding `claim_root_with_hotkey` in the same batch is included)."
        return Call('SubtensorModule', 'move_stake', {'origin_hotkey': origin_hotkey, 'destination_hotkey': destination_hotkey, 'origin_netuid': origin_netuid, 'destination_netuid': destination_netuid, 'alpha_amount': alpha_amount})

    @staticmethod
    def move_stake_limit(origin_hotkey: 'AccountId32', destination_hotkey: 'AccountId32', origin_netuid: 'NetUid', destination_netuid: 'NetUid', alpha_amount: 'AlphaBalance', limit_price: 'TaoBalance', allow_partial: 'bool') -> Call:
        'Moves stake from one hotkey to another and, when the subnets differ, protects the swap with a relative price limit.  `limit_price` is the minimum acceptable destination-alpha per origin-alpha ratio, scaled by 1e9. When `allow_partial` is false the call is fill-or-kill; otherwise it moves only the amount executable before the limit is crossed. `alpha_amount` of `AlphaBalance::MAX` means the live origin position at execution.'
        return Call('SubtensorModule', 'move_stake_limit', {'origin_hotkey': origin_hotkey, 'destination_hotkey': destination_hotkey, 'origin_netuid': origin_netuid, 'destination_netuid': destination_netuid, 'alpha_amount': alpha_amount, 'limit_price': limit_price, 'allow_partial': allow_partial})

    @staticmethod
    def pow_register(netuid: 'NetUid', work_block: 'u64', nonce: 'u64', work: 'Any', hotkey: 'AccountId32') -> Call:
        'Register by owner-enabled PoW, without TAO burn, collateral purchase, or transaction fee. The signing coldkey is bound into the proof. Transaction validation verifies the proof before pool admission.'
        return Call('SubtensorModule', 'pow_register', {'netuid': netuid, 'work_block': work_block, 'nonce': nonce, 'work': work, 'hotkey': hotkey})

    @staticmethod
    def recycle_alpha(hotkey: 'AccountId32', amount: 'AlphaBalance', netuid: 'NetUid') -> Call:
        'Recycles alpha from a cold/hot key pair, reducing AlphaOut on a subnet  # Arguments * `origin`: The origin of the call (must be signed by the coldkey) * `hotkey`: The hotkey account * `amount`: The amount of alpha to recycle * `netuid`: The subnet ID  # Events Emits a `TokensRecycled` event on success.'
        return Call('SubtensorModule', 'recycle_alpha', {'hotkey': hotkey, 'amount': amount, 'netuid': netuid})

    @staticmethod
    def redeem_basket(hotkey: 'AccountId32', shares: 'Any', min_tao_out: 'TaoBalance') -> Call:
        "Redeems `shares` (or all owed shares when `None`) of a validator's beta basket directly to the caller's free TAO balance, leaving root stake, the root withdrawal hold, and separately owed deferred dividends untouched."
        return Call('SubtensorModule', 'redeem_basket', {'hotkey': hotkey, 'shares': shares, 'min_tao_out': min_tao_out})

    @staticmethod
    def register(netuid: 'NetUid', block_number: 'u64', nonce: 'u64', work: 'Any', hotkey: 'AccountId32', coldkey: 'AccountId32') -> Call:
        'Registers a new neuron to the subnetwork.  # Arguments * `origin`: The signature of the calling hotkey.  * `netuid`: The u16 network identifier.  * `block_number`: Block hash used to prove work done.  * `nonce`: Positive integer nonce used in POW.  * `work`: Vector encoded bytes representing work done.  * `hotkey`: Hotkey to be registered to the network.  * `coldkey`: Associated coldkey account.  # Events * `NeuronRegistered`: On successfully registering a uid to a neuron slot on a subnetwork.  # Errors * `MechanismDoesNotExist`: Attempting to register to a non existent network.  * `TooManyRegistrationsThisBlock`: This registration exceeds the total allowed on this network this block.  * `HotKeyAlreadyRegisteredInSubNet`: The hotkey is already registered on this network.  * `InvalidWorkBlock`: The work has been performed on a stale, future, or non existent block.  * `InvalidDifficulty`: The work does not match the difficulty.  * `InvalidSeal`: The seal is incorrect.'
        return Call('SubtensorModule', 'register', {'netuid': netuid, 'block_number': block_number, 'nonce': nonce, 'work': work, 'hotkey': hotkey, 'coldkey': coldkey})

    @staticmethod
    def register_leased_network(emissions_share: 'Percent', end_block: 'Any') -> Call:
        "Register a new leased network.  The crowdloan's contributions are used to compute the share of the emissions that the contributors will receive as dividends.  The leftover cap is refunded to the contributors and the beneficiary.  # Arguments * `origin`: The signature of the caller's coldkey.  * `emissions_share`: The share of the emissions that the contributors will receive as dividends.  * `end_block`: The block at which the lease will end. If not defined, the lease is perpetual."
        return Call('SubtensorModule', 'register_leased_network', {'emissions_share': emissions_share, 'end_block': end_block})

    @staticmethod
    def register_limit(netuid: 'NetUid', hotkey: 'AccountId32', limit_price: 'u64') -> Call:
        'User register a new subnetwork via burning token, but only if the on-chain burn price for this block is <= `limit_price`.  `limit_price` is expressed in the same TaoCurrency/u64 units as `Burn`.'
        return Call('SubtensorModule', 'register_limit', {'netuid': netuid, 'hotkey': hotkey, 'limit_price': limit_price})

    @staticmethod
    def register_network(hotkey: 'AccountId32') -> Call:
        'User register a new subnetwork'
        return Call('SubtensorModule', 'register_network', {'hotkey': hotkey})

    @staticmethod
    def register_network_with_identity(hotkey: 'AccountId32', identity: 'Any') -> Call:
        'User register a new subnetwork'
        return Call('SubtensorModule', 'register_network_with_identity', {'hotkey': hotkey, 'identity': identity})

    @staticmethod
    def release_own_coldkey_swap_destination_reservation() -> Call:
        "Destination-authorized release of a coldkey-swap destination reservation.  V2 announce takes the destination in cleartext and exclusively reserves it. The reserved account can free that hold so a third party cannot squat someone else's coldkey indefinitely. Reservations also expire after `when + ColdkeySwapReannouncementDelay`."
        return Call('SubtensorModule', 'release_own_coldkey_swap_destination_reservation', {})

    @staticmethod
    def remove_stake(hotkey: 'AccountId32', netuid: 'NetUid', amount_unstaked: 'AlphaBalance') -> Call:
        "Remove stake from the staking account. The call must be made from the coldkey account attached to the neuron metadata. Only this key has permission to make staking and unstaking requests.  # Arguments * `origin`: The signature of the caller's coldkey.  * `hotkey`: The associated hotkey account.  * `netuid`: Subnetwork UID.  * `amount_unstaked`: The amount of stake to be added to the hotkey staking account.  # Events * `StakeRemoved`: On the successfully removing stake from the hotkey account.  # Errors * `NotRegistered`: Thrown if the account we are attempting to unstake from is non existent.  * `NonAssociatedColdKey`: Thrown if the coldkey does not own the hotkey we are unstaking from.  * `NotEnoughStakeToWithdraw`: Thrown if there is not enough stake on the hotkey to withdwraw this amount."
        return Call('SubtensorModule', 'remove_stake', {'hotkey': hotkey, 'netuid': netuid, 'amount_unstaked': amount_unstaked})

    @staticmethod
    def remove_stake_full_limit(hotkey: 'AccountId32', netuid: 'NetUid', limit_price: 'Any') -> Call:
        'Removes all stake from a hotkey on a subnet with a price limit. This extrinsic allows to specify the limit price for alpha token at which or better (higher) the staking should execute. Without limit_price it remove all the stake similar to `remove_stake` extrinsic'
        return Call('SubtensorModule', 'remove_stake_full_limit', {'hotkey': hotkey, 'netuid': netuid, 'limit_price': limit_price})

    @staticmethod
    def remove_stake_limit(hotkey: 'AccountId32', netuid: 'NetUid', amount_unstaked: 'AlphaBalance', limit_price: 'TaoBalance', allow_partial: 'bool') -> Call:
        "Removes stake from a hotkey on a subnet with a price limit. This extrinsic allows to specify the limit price for alpha token at which or better (higher) the staking should execute.  In case if slippage occurs and the price shall move beyond the limit price, the staking order may execute only partially or not execute at all.  # Arguments * `origin`: The signature of the caller's coldkey.  * `hotkey`: The associated hotkey account.  * `netuid`: Subnetwork UID.  * `amount_unstaked`: The amount of stake to be added to the hotkey staking account.  * `limit_price`: The limit price expressed in units of RAO per one Alpha.  * `allow_partial`: Allows partial execution of the amount. If set to false, this becomes fill or kill type of order.  # Events * `StakeRemoved`: On the successfully removing stake from the hotkey account.  # Errors * `NotRegistered`: Thrown if the account we are attempting to unstake from is non existent.  * `NonAssociatedColdKey`: Thrown if the coldkey does not own the hotkey we are unstaking from.  * `NotEnoughStakeToWithdraw`: Thrown if there is not enough stake on the hotkey to withdwraw this amount."
        return Call('SubtensorModule', 'remove_stake_limit', {'hotkey': hotkey, 'netuid': netuid, 'amount_unstaked': amount_unstaked, 'limit_price': limit_price, 'allow_partial': allow_partial})

    @staticmethod
    def reset_coldkey_swap(coldkey: 'AccountId32') -> Call:
        'Reset a coldkey swap by clearing the announcement and dispute status.  The dispatch origin of this call must be root.  * `coldkey`: The coldkey to reset the swap for.'
        return Call('SubtensorModule', 'reset_coldkey_swap', {'coldkey': coldkey})

    @staticmethod
    def reset_coldkey_swap_keep_locked(coldkey: 'AccountId32') -> Call:
        'Reset a coldkey swap while retaining its recovery lock.  Clears the announcement and active dispute. New announcements are closed, so the coldkey can only submit encrypted transactions and remove its own proxy announcements until a full reset. Uses the existing dispute entry with block zero.  The dispatch origin of this call must be root.  * `coldkey`: The coldkey to reset the swap for while keeping it locked.'
        return Call('SubtensorModule', 'reset_coldkey_swap_keep_locked', {'coldkey': coldkey})

    @staticmethod
    def reveal_mechanism_weights(netuid: 'NetUid', mecid: 'MechId', uids: 'Any', values: 'Any', salt: 'Any', version_key: 'u64') -> Call:
        'Used to reveal the weights for a previously committed hash for mechanisms.  # Arguments * `origin`: The signature of the revealing hotkey.  * `netuid`: The u16 network identifier.  * `mecid`: The u8 mechanism identifier.  * `uids`: The uids for the weights being revealed.  * `values`: The values of the weights being revealed.  * `salt`: The salt used to generate the commit hash.  * `version_key`: The network version key.  # Errors * `CommitRevealDisabled`: Attempting to reveal weights when the commit-reveal mechanism is disabled.  * `NoWeightsCommitFound`: Attempting to reveal weights without an existing commit.  * `ExpiredWeightCommit`: Attempting to reveal a weight commit that has expired.  * `RevealTooEarly`: Attempting to reveal weights outside the valid reveal period.  * `InvalidRevealCommitHashNotMatch`: The revealed hash does not match any committed hash.'
        return Call('SubtensorModule', 'reveal_mechanism_weights', {'netuid': netuid, 'mecid': mecid, 'uids': uids, 'values': values, 'salt': salt, 'version_key': version_key})

    @staticmethod
    def reveal_mechanism_weights_for(netuid: 'NetUid', mecid: 'MechId', hotkey: 'AccountId32', uids: 'Any', values: 'Any', salt: 'Any', version_key: 'u64') -> Call:
        "Reveals a validator's hash commit through its mechanism delegate."
        return Call('SubtensorModule', 'reveal_mechanism_weights_for', {'netuid': netuid, 'mecid': mecid, 'hotkey': hotkey, 'uids': uids, 'values': values, 'salt': salt, 'version_key': version_key})

    @staticmethod
    def reveal_weights(netuid: 'NetUid', uids: 'Any', values: 'Any', salt: 'Any', version_key: 'u64') -> Call:
        'Used to reveal the weights for a previously committed hash.  # Arguments * `origin`: The signature of the revealing hotkey.  * `netuid`: The u16 network identifier.  * `uids`: The uids for the weights being revealed.  * `values`: The values of the weights being revealed.  * `salt`: The salt used to generate the commit hash.  * `version_key`: The network version key.  # Errors * `CommitRevealDisabled`: Attempting to reveal weights when the commit-reveal mechanism is disabled.  * `NoWeightsCommitFound`: Attempting to reveal weights without an existing commit.  * `ExpiredWeightCommit`: Attempting to reveal a weight commit that has expired.  * `RevealTooEarly`: Attempting to reveal weights outside the valid reveal period.  * `InvalidRevealCommitHashNotMatch`: The revealed hash does not match any committed hash.'
        return Call('SubtensorModule', 'reveal_weights', {'netuid': netuid, 'uids': uids, 'values': values, 'salt': salt, 'version_key': version_key})

    @staticmethod
    def root_dissolve_network(netuid: 'NetUid') -> Call:
        'Remove a subnetwork The caller must be root'
        return Call('SubtensorModule', 'root_dissolve_network', {'netuid': netuid})

    @staticmethod
    def root_register(hotkey: 'AccountId32') -> Call:
        "Register the hotkey to root network.  Admission is burn-based: the coldkey pays the root burn price (demand-priced like subnet registration), recycled out of issuance. No prior stake is required. When the network is full, the lowest-staked non-immune member is pruned to make room.  After a successful registration, the hotkey is auto-childkeyed to every existing subnet owner unless the validator opted out of auto parent delegation. Pruning a seat clears that validator's protocol auto-parent edges.  Declared weight is `WeightInfo::root_register` plus the evicted hotkey's two possible pending-dividend flushes and a `TotalNetworks`-scaled `DbWeight` term for the per-subnet persist (and prune cleanup). Re-benchmark on reference hardware so the base measurement includes that work."
        return Call('SubtensorModule', 'root_register', {'hotkey': hotkey})

    @staticmethod
    def schedule_swap_coldkey(new_coldkey: 'AccountId32') -> Call:
        'Schedules a coldkey swap operation to be executed at a future block.  # Note This function is deprecated; please migrate to `swap_coldkey`.'
        return Call('SubtensorModule', 'schedule_swap_coldkey', {'new_coldkey': new_coldkey})

    @staticmethod
    def serve_axon(netuid: 'NetUid', version: 'u32', ip: 'u128', port: 'u16', ip_type: 'u8', protocol: 'u8', placeholder1: 'u8', placeholder2: 'u8') -> Call:
        'Serves or updates axon /prometheus information for the neuron associated with the caller. If the caller is already registered the metadata is updated. If the caller is not registered this call throws NotRegistered.  # Arguments * `origin`: The signature of the caller.  * `netuid`: The u16 network identifier.  * `version`: The bittensor version identifier.  * `ip`: The endpoint ip information as a u128 encoded integer.  * `port`: The endpoint port information as a u16 encoded integer.  * `ip_type`: The endpoint ip version as a u8, 4 or 6.  * `protocol`: UDP:1 or TCP:0.  * `placeholder1`: Placeholder for further extra params.  * `placeholder2`: Placeholder for further extra params.  # Events * `AxonServed`: On successfully serving the axon info.  # Errors * `MechanismDoesNotExist`: Attempting to set weights on a non-existent network.  * `NotRegistered`: Attempting to set weights from a non registered account.  * `InvalidIpType`: The ip type is not 4 or 6.  * `InvalidIpAddress`: The numerically encoded ip address does not resolve to a proper ip.  * `ServingRateLimitExceeded`: Attempting to set prometheus information withing the rate limit min.'
        return Call('SubtensorModule', 'serve_axon', {'netuid': netuid, 'version': version, 'ip': ip, 'port': port, 'ip_type': ip_type, 'protocol': protocol, 'placeholder1': placeholder1, 'placeholder2': placeholder2})

    @staticmethod
    def serve_axon_tls(netuid: 'NetUid', version: 'u32', ip: 'u128', port: 'u16', ip_type: 'u8', protocol: 'u8', placeholder1: 'u8', placeholder2: 'u8', certificate: 'Any') -> Call:
        'Same as `serve_axon` but takes a certificate as an extra optional argument. Serves or updates axon /prometheus information for the neuron associated with the caller. If the caller is already registered the metadata is updated. If the caller is not registered this call throws NotRegistered.  # Arguments * `origin`: The signature of the caller.  * `netuid`: The u16 network identifier.  * `version`: The bittensor version identifier.  * `ip`: The endpoint ip information as a u128 encoded integer.  * `port`: The endpoint port information as a u16 encoded integer.  * `ip_type`: The endpoint ip version as a u8, 4 or 6.  * `protocol`: UDP:1 or TCP:0.  * `placeholder1`: Placeholder for further extra params.  * `placeholder2`: Placeholder for further extra params.  * `certificate`: TLS certificate for inter neuron communitation.  # Events * `AxonServed`: On successfully serving the axon info.  # Errors * `MechanismDoesNotExist`: Attempting to set weights on a non-existent network.  * `NotRegistered`: Attempting to set weights from a non registered account.  * `InvalidIpType`: The ip type is not 4 or 6.  * `InvalidIpAddress`: The numerically encoded ip address does not resolve to a proper ip.  * `ServingRateLimitExceeded`: Attempting to set prometheus information withing the rate limit min.'
        return Call('SubtensorModule', 'serve_axon_tls', {'netuid': netuid, 'version': version, 'ip': ip, 'port': port, 'ip_type': ip_type, 'protocol': protocol, 'placeholder1': placeholder1, 'placeholder2': placeholder2, 'certificate': certificate})

    @staticmethod
    def serve_prometheus(netuid: 'NetUid', version: 'u32', ip: 'u128', port: 'u16', ip_type: 'u8') -> Call:
        'Set prometheus information for the neuron. # Arguments * `origin`: The signature of the calling hotkey.  * `netuid`: The u16 network identifier.  * `version`: The bittensor version identifier.  * `ip`: The prometheus ip information as a u128 encoded integer.  * `port`: The prometheus port information as a u16 encoded integer.  * `ip_type`: The ip type v4 or v6.'
        return Call('SubtensorModule', 'serve_prometheus', {'netuid': netuid, 'version': version, 'ip': ip, 'port': port, 'ip_type': ip_type})

    @staticmethod
    def set_activity_cutoff_factor(netuid: 'NetUid', factor_milli: 'u32') -> Call:
        'Deprecated compatibility entry point retained for call-index stability. This call charges a fee, returns success, and does not modify state. Use `AdminUtils::sudo_set_activity_cutoff_factor` to change the factor.'
        return Call('SubtensorModule', 'set_activity_cutoff_factor', {'netuid': netuid, 'factor_milli': factor_milli})

    @staticmethod
    def set_auto_parent_delegation_enabled(hotkey: 'AccountId32', enabled: 'bool') -> Call:
        "Allows a root validator to toggle auto parent delegation. When enabled (the default), the validator is childkeyed to subnet owners on new subnet registration and on this validator's own root registration."
        return Call('SubtensorModule', 'set_auto_parent_delegation_enabled', {'hotkey': hotkey, 'enabled': enabled})

    @staticmethod
    def set_childkey_take(hotkey: 'AccountId32', netuid: 'NetUid', take: 'PerU16') -> Call:
        'Sets the childkey take for a given hotkey.  This function allows a coldkey to set the childkey take for a given hotkey. The childkey take determines the proportion of stake that the hotkey keeps for itself when distributing stake to its children.  # Arguments * `origin`: The signature of the calling coldkey. Setting childkey take can only be done by the coldkey.  * `hotkey`: The hotkey for which the childkey take will be set.  * `take`: The new childkey take value. This is a ratio represented in parts per 65535, where 65535 represents 100%.  # Events * `ChildkeyTakeSet`: On successfully setting the childkey take for a hotkey.  # Errors * `NonAssociatedColdKey`: The coldkey does not own the hotkey. * `InvalidChildkeyTake`: The provided take value is invalid (greater than the maximum allowed take). * `TxChildkeyTakeRateLimitExceeded`: The rate limit for changing childkey take has been exceeded.'
        return Call('SubtensorModule', 'set_childkey_take', {'hotkey': hotkey, 'netuid': netuid, 'take': take})

    @staticmethod
    def set_children(hotkey: 'AccountId32', netuid: 'NetUid', children: 'Any') -> Call:
        "Set a single child for a given hotkey on a specified network.  This function allows a coldkey to set a single child for a given hotkey on a specified network. The proportion of the hotkey's stake to be allocated to the child is also specified.  # Arguments * `origin`: The signature of the calling coldkey. Setting a hotkey child can only be done by the coldkey.  * `hotkey`: The hotkey which will be assigned the child.  * `child`: The child which will be assigned to the hotkey.  * `netuid`: The u16 network identifier where the childkey will exist.  * `proportion`: Proportion of the hotkey's stake to be given to the child, the value must be u64 normalized.  # Events * `ChildAddedSingular`: On successfully registering a child to a hotkey.  # Errors * `MechanismDoesNotExist`: Attempting to register to a non-existent network. * `RegistrationNotPermittedOnRootSubnet`: Attempting to register a child on the root network. * `NonAssociatedColdKey`: The coldkey does not own the hotkey or the child is the same as the hotkey. * `HotKeyAccountNotExists`: The hotkey account does not exist.  # Note 1. **Signature Verification**: Ensures that the caller has signed the transaction, verifying the coldkey. 2. **Root Network Check**: Ensures that the delegation is not on the root network, as child hotkeys are not valid on the root. 3. **Network Existence Check**: Ensures that the specified network exists. 4. **Ownership Verification**: Ensures that the coldkey owns the hotkey. 5. **Hotkey Account Existence Check**: Ensures that the hotkey account already exists. 6. **Child-Hotkey Distinction**: Ensures that the child is not the same as the hotkey. 7. **Old Children Cleanup**: Removes the hotkey from the parent list of its old children. 8. **New Children Assignment**: Assigns the new child to the hotkey and updates the parent list for the new child."
        return Call('SubtensorModule', 'set_children', {'hotkey': hotkey, 'netuid': netuid, 'children': children})

    @staticmethod
    def set_coldkey_auto_stake_hotkey(netuid: 'NetUid', hotkey: 'AccountId32') -> Call:
        "Set the autostake destination hotkey for a coldkey.  The caller selects a hotkey where all future rewards will be automatically staked.  # Arguments * `origin`: The signature of the caller's coldkey.  * `hotkey`: The hotkey account to designate as the autostake destination."
        return Call('SubtensorModule', 'set_coldkey_auto_stake_hotkey', {'netuid': netuid, 'hotkey': hotkey})

    @staticmethod
    def set_gamma_deposit_daily_spend_cap(hotkey: 'AccountId32', netuid: 'NetUid', daily_spend_cap: 'Any') -> Call:
        "Sets the daily spend cap of the signer's gamma deposit at `hotkey`; `None` removes it. A changed cap keeps what the deposit can spend now, up to the new cap."
        return Call('SubtensorModule', 'set_gamma_deposit_daily_spend_cap', {'hotkey': hotkey, 'netuid': netuid, 'daily_spend_cap': daily_spend_cap})

    @staticmethod
    def set_identity(name: 'Any', url: 'Any', github_repo: 'Any', image: 'Any', discord: 'Any', description: 'Any', additional: 'Any') -> Call:
        'Set prometheus information for the neuron. # Arguments * `origin`: The signature of the calling hotkey.  * `netuid`: The u16 network identifier.  * `version`: The bittensor version identifier.  * `ip`: The prometheus ip information as a u128 encoded integer.  * `port`: The prometheus port information as a u16 encoded integer.  * `ip_type`: The ip type v4 or v6.'
        return Call('SubtensorModule', 'set_identity', {'name': name, 'url': url, 'github_repo': github_repo, 'image': image, 'discord': discord, 'description': description, 'additional': additional})

    @staticmethod
    def set_mech_weight_delegate(netuid: 'NetUid', mecid: 'MechId', delegate: 'Any') -> Call:
        'Authorizes an account to set weights for this registered hotkey on one mechanism.'
        return Call('SubtensorModule', 'set_mech_weight_delegate', {'netuid': netuid, 'mecid': mecid, 'delegate': delegate})

    @staticmethod
    def set_mechanism_weights(netuid: 'NetUid', mecid: 'MechId', dests: 'Any', weights: 'Any', version_key: 'u64') -> Call:
        'Sets the caller weights for the incentive mechanism for mechanisms. The call can be made from the hotkey account so is potentially insecure, however, the damage of changing weights is minimal if caught early. This function includes all the checks that the passed weights meet the requirements. Stored weights are u16s max-upscaled by the pallet, so the largest non-zero supplied weight is stored as `u16::MAX`. The weights determine how inflation propagates outward from this peer.  # Note Input weights are relative. They do not need to sum to a particular value before submission.  # Arguments * `origin`: The caller, a hotkey who wishes to set their weights.  * `netuid`: The network uid we are setting these weights on.  * `mecid`: The u8 mechnism identifier.  * `dests`: The edge endpoint for the weight, i.e. j for w_ij.  * `weights`: Relative u16-encoded weights, max-upscaled by the pallet before storage.  * `version_key`: The network version key to check if the validator is up to date.  # Events * `WeightsSet`: On successfully setting the weights on chain.  # Errors * `MechanismDoesNotExist`: Attempting to set weights on a non-existent network.  * `NotRegistered`: Attempting to set weights from a non registered account.  * `WeightVecNotEqualSize`: Attempting to set weights with uids not of same length.  * `DuplicateUids`: Attempting to set weights with duplicate uids.  * `UidsLengthExceedUidsInSubNet`: Attempting to set weights above the max allowed uids.  * `UidVecContainInvalidOne`: Attempting to set weights with invalid uids.  * `WeightVecLengthIsLow`: Attempting to set weights with fewer weights than min.  * `MaxWeightExceeded`: Attempting to set weights with max value exceeding limit.'
        return Call('SubtensorModule', 'set_mechanism_weights', {'netuid': netuid, 'mecid': mecid, 'dests': dests, 'weights': weights, 'version_key': version_key})

    @staticmethod
    def set_mechanism_weights_for(netuid: 'NetUid', mecid: 'MechId', hotkey: 'AccountId32', dests: 'Any', weights: 'Any', version_key: 'u64') -> Call:
        "Sets weights as the validator's authorized delegate on this mechanism only."
        return Call('SubtensorModule', 'set_mechanism_weights_for', {'netuid': netuid, 'mecid': mecid, 'hotkey': hotkey, 'dests': dests, 'weights': weights, 'version_key': version_key})

    @staticmethod
    def set_min_collateral(netuid: 'NetUid', hotkey: 'AccountId32', min_locked: 'AlphaBalance') -> Call:
        "Sets the self-maintaining collateral floor for the signer's hotkey on a subnet.  The drain never releases the lock below the floor, and while the lock is under it, earned emission is captured into the lock until the floor is met — so a miner tracking a validator-published collateral requirement does not need to keep re-locking drained funds. Zero clears the floor and restores pure drain behavior.  # Arguments * `origin`: Signed by the coldkey that owns `hotkey`. * `netuid`: The subnet the floor applies to. * `hotkey`: The miner hotkey the floor applies to. * `min_locked`: The floor, in alpha; zero clears it.  # Errors * `RegistrationNotPermittedOnRootSubnet`: `netuid` is the root network. * `SubnetNotExists`: The subnet does not exist. * `HotKeyAccountNotExists`: The hotkey account does not exist. * `NonAssociatedColdKey`: The signer does not own `hotkey`.  # Events Emits `MinCollateralSet` on success."
        return Call('SubtensorModule', 'set_min_collateral', {'netuid': netuid, 'hotkey': hotkey, 'min_locked': min_locked})

    @staticmethod
    def set_pending_childkey_cooldown(cooldown: 'u64') -> Call:
        'Sets the pending childkey cooldown ceiling (in blocks). Root only.  Scheduling delay is `min(cooldown, subnet tempo)`. Values at or above tempo (including the default 7_200) yield a one-tempo activation delay; smaller values shorten it (0 disables the delay, used in tests).'
        return Call('SubtensorModule', 'set_pending_childkey_cooldown', {'cooldown': cooldown})

    @staticmethod
    def set_perpetual_lock(netuid: 'NetUid', enabled: 'bool') -> Call:
        "Sets or clears the caller's perpetual lock flag for a subnet.  Locks decay by default. When enabled, the caller's individual lock does not unlock through locked-mass decay. Passing `false` returns the caller's lock to normal decay."
        return Call('SubtensorModule', 'set_perpetual_lock', {'netuid': netuid, 'enabled': enabled})

    @staticmethod
    def set_reject_locked_alpha(enabled: 'bool') -> Call:
        'Sets or clears whether the caller rejects incoming locked alpha payments.  Coldkeys reject locked alpha by default. Passing `false` opts the caller into receiving locked alpha through stake transfers.'
        return Call('SubtensorModule', 'set_reject_locked_alpha', {'enabled': enabled})

    @staticmethod
    def set_reject_staking_hotkey_growth(enabled: 'bool') -> Call:
        'Opt out of staking-hotkey list growth caused by other accounts. Existing destinations and hotkeys owned by the recipient can still receive transfers.'
        return Call('SubtensorModule', 'set_reject_staking_hotkey_growth', {'enabled': enabled})

    @staticmethod
    def set_service(netuid: 'NetUid', hotkey: 'AccountId32', url: 'BoundedVec') -> Call:
        "Sets the service of the coldkey's hotkey on the subnet: the url where it describes its services. The hotkey must be registered on the subnet with a validator permit, or be the subnet owner's hotkey signed for by the subnet owner. An empty url removes the service."
        return Call('SubtensorModule', 'set_service', {'netuid': netuid, 'hotkey': hotkey, 'url': url})

    @staticmethod
    def set_subnet_identity(netuid: 'NetUid', subnet_name: 'Any', github_repo: 'Any', subnet_contact: 'Any', subnet_url: 'Any', discord: 'Any', description: 'Any', logo_url: 'Any', additional: 'Any') -> Call:
        'Set the identity information for a subnet. # Arguments * `origin`: The signature of the calling coldkey, which must be the owner of the subnet.  * `netuid`: The unique network identifier of the subnet.  * `subnet_name`: The name of the subnet.  * `github_repo`: The GitHub repository associated with the subnet identity.  * `subnet_contact`: The contact information for the subnet.'
        return Call('SubtensorModule', 'set_subnet_identity', {'netuid': netuid, 'subnet_name': subnet_name, 'github_repo': github_repo, 'subnet_contact': subnet_contact, 'subnet_url': subnet_url, 'discord': discord, 'description': description, 'logo_url': logo_url, 'additional': additional})

    @staticmethod
    def set_tempo(netuid: 'NetUid', tempo: 'u16') -> Call:
        'Deprecated compatibility entry point retained for call-index stability. This call charges a fee, returns success, and does not modify state. Use `AdminUtils::sudo_set_tempo` to change subnet tempo.'
        return Call('SubtensorModule', 'set_tempo', {'netuid': netuid, 'tempo': tempo})

    @staticmethod
    def set_weights(netuid: 'NetUid', dests: 'Any', weights: 'Any', version_key: 'u64') -> Call:
        'Sets the caller weights for the incentive mechanism. The call can be made from the hotkey account so is potentially insecure, however, the damage of changing weights is minimal if caught early. This function includes all the checks that the passed weights meet the requirements. Stored weights are u16s max-upscaled by the pallet, so the largest non-zero supplied weight is stored as `u16::MAX`. The weights determine how inflation propagates outward from this peer.  # Note Input weights are relative. They do not need to sum to a particular value before submission.  # Arguments * `origin`: The caller, a hotkey who wishes to set their weights.  * `netuid`: The network uid we are setting these weights on.  * `dests`: The edge endpoint for the weight, i.e. j for w_ij.  * `weights`: Relative u16-encoded weights, max-upscaled by the pallet before storage.  * `version_key`: The network version key to check if the validator is up to date.  # Events * `WeightsSet`: On successfully setting the weights on chain.  # Errors * `MechanismDoesNotExist`: Attempting to set weights on a non-existent network.  * `NotRegistered`: Attempting to set weights from a non registered account.  * `WeightVecNotEqualSize`: Attempting to set weights with uids not of same length.  * `DuplicateUids`: Attempting to set weights with duplicate uids.  * `UidsLengthExceedUidsInSubNet`: Attempting to set weights above the max allowed uids.  * `UidVecContainInvalidOne`: Attempting to set weights with invalid uids.  * `WeightVecLengthIsLow`: Attempting to set weights with fewer weights than min.  * `MaxWeightExceeded`: Attempting to set weights with max value exceeding limit.'
        return Call('SubtensorModule', 'set_weights', {'netuid': netuid, 'dests': dests, 'weights': weights, 'version_key': version_key})

    @staticmethod
    def spend_gamma(service: 'AccountId32', netuid: 'NetUid', amount: 'GammaBalance') -> Call:
        "Spends `amount` of the signer's gamma deposit on `netuid` at `service`, a hotkey with a service on the subnet, and adds it to what the signer has spent there. The amount is at least 0.1 gamma unless it empties the deposit, and within the deposit's balance and what its daily spend cap allows. Pays no fee: an invalid spend is refused before it enters a block, and a valid one burns its amount."
        return Call('SubtensorModule', 'spend_gamma', {'service': service, 'netuid': netuid, 'amount': amount})

    @staticmethod
    def stake_into_basket(hotkey: 'AccountId32', amount_staked: 'TaoBalance') -> Call:
        "Stakes TAO from the caller's balance directly into a validator's basket.  The TAO enters by the fund's current holdings: it is split pro-rata across every holding by realizable value and buys each one, so the deposit acquires the exposure the fund already has and stays symmetric with claims (which redeem pro-rata of every holding). A deposit into a fund with no holdings is held as the fund's root (TAO cash) slot. Inflows never change a fund's composition; only the validator's [`Pallet::swap_basket`] trades do. The caller is credited a fund entitlement at the fund's pre-buy realizable NAV, priced against the realizable value the deposit added — the depositor bears their own entry slippage and swap fees. The credited entitlement is redeemable through [`Pallet::claim_root_with_hotkey`] (or coldkey-wide [`Pallet::claim_root`]); it does not require or affect root stake, and it does not change any staker's dividend accrual.  # Arguments * `origin`: The signature of the caller's coldkey. * `hotkey`: The root-registered validator whose basket to deposit into. * `amount_staked`: TAO to take from the caller's balance and deploy.  # Events * `BasketStakedIn`: On success, with the TAO taken, the realizable value added, and the entitlement credited.  # Errors * `HotKeyAccountNotExists`: The hotkey is not a registered account. * `HotKeyNotRegisteredInSubNet`: The hotkey is not registered on root. * `AmountTooLow`: Below the minimum stake, the deposit's realizable value rounds to zero entitlement, or a holding cannot be priced (or would receive a zero-TAO slice) so the deposit cannot buy every position its shares claim. * `NotEnoughBalanceToStake`: The caller cannot cover `amount_staked`."
        return Call('SubtensorModule', 'stake_into_basket', {'hotkey': hotkey, 'amount_staked': amount_staked})

    @staticmethod
    def start_call(netuid: 'NetUid') -> Call:
        'Initiates a call on a subnet.  # Arguments * `origin`: The origin of the call, which must be signed by the subnet owner. * `netuid`: The unique identifier of the subnet on which the call is being initiated.  # Events Emits a `FirstEmissionBlockNumberSet` event on success.'
        return Call('SubtensorModule', 'start_call', {'netuid': netuid})

    @staticmethod
    def subnet_owner_remark(netuid: 'NetUid', remark: 'Any') -> Call:
        'Emit a bounded (at most 256 bytes), per-subnet rate-limited remark scoped to `netuid`.  Signed origin must be the current owner coldkey of `netuid` (including via `ProxyType::Owner`). Enforces a 100-block cooldown per subnet.'
        return Call('SubtensorModule', 'subnet_owner_remark', {'netuid': netuid, 'remark': remark})

    @staticmethod
    def sudo_set_max_childkey_take(take: 'PerU16') -> Call:
        'Sets the maximum allowed childkey take.  This function can only be called by the root origin.  # Arguments * `origin`: The origin of the call, must be root. * `take`: The new maximum childkey take value.  # Errors * `BadOrigin`: If the origin is not root.'
        return Call('SubtensorModule', 'sudo_set_max_childkey_take', {'take': take})

    @staticmethod
    def sudo_set_min_childkey_take(take: 'PerU16') -> Call:
        'Sets the minimum allowed childkey take.  This function can only be called by the root origin.  # Arguments * `origin`: The origin of the call, must be root. * `take`: The new minimum childkey take value.  # Errors * `BadOrigin`: If the origin is not root.'
        return Call('SubtensorModule', 'sudo_set_min_childkey_take', {'take': take})

    @staticmethod
    def sudo_set_root_claim_threshold(netuid: 'NetUid', new_value: 'u64') -> Call:
        '--- Sets the root claim dust threshold (sudo). Basket redemption is fund-level, so only the `NetUid::ROOT` entry is meaningful; other netuids are rejected.'
        return Call('SubtensorModule', 'sudo_set_root_claim_threshold', {'netuid': netuid, 'new_value': new_value})

    @staticmethod
    def sudo_set_tx_childkey_take_rate_limit(tx_rate_limit: 'u64') -> Call:
        'Sets the transaction rate limit for changing childkey take.  This function can only be called by the root origin.  # Arguments * `origin`: The origin of the call, must be root. * `tx_rate_limit`: The new rate limit in blocks.  # Errors * `BadOrigin`: If the origin is not root.'
        return Call('SubtensorModule', 'sudo_set_tx_childkey_take_rate_limit', {'tx_rate_limit': tx_rate_limit})

    @staticmethod
    def sudo_set_voting_power_ema_alpha(netuid: 'NetUid', alpha: 'u64') -> Call:
        'Sets the EMA alpha value for voting power calculation on a subnet.  This function can only be called by root (sudo). Higher alpha = faster response to stake changes. Alpha is stored as u64 with 18 decimal precision (1.0 = 10^18).  # Arguments * `origin`: The origin of the call, must be root. * `netuid`: The subnet to set the alpha for. * `alpha`: The new alpha value (u64 with 18 decimal precision).  # Errors * `BadOrigin`: If the origin is not root. * `SubnetNotExist`: If the subnet does not exist. * `InvalidVotingPowerEmaAlpha`: If alpha is greater than 10^18 (1.0).'
        return Call('SubtensorModule', 'sudo_set_voting_power_ema_alpha', {'netuid': netuid, 'alpha': alpha})

    @staticmethod
    def swap_basket(hotkey: 'AccountId32', origin_netuid: 'NetUid', destination_netuid: 'NetUid', amount: 'AlphaBalance', min_amount_out: 'u64') -> Call:
        "--- Rebalances a root validator's beta basket: sells `amount` of the fund's `origin_netuid` holding for TAO and buys `destination_netuid` with it. Either side may be root (netuid 0), the fund's TAO cash slot. Fund shares and staker entitlements are unchanged; only the fund's composition moves.  Guardrails: each AMM leg must fill fully within the configured `BasketTradeMaxSlippageBps` of its `BasketTradePriceReference` (5% from spot by default; legacy strictest-of-EMAs-and-spot is available); the TAO through the middle is taken from the fund's turnover bucket (`BasketDailyTurnoverCap` of NAV, refilling over `BasketTradeRefillBlocks`); the destination holding may not end above `BasketLiquidityCap` of the destination pool's alpha reserve, nor above `BasketConcentrationCap` of NAV. Trading must be enabled network-wide and not frozen for the hotkey by governance. On top of the protocol band the caller may set its own floor: the buy leg must credit at least `min_amount_out` or the trade rolls back.  # Arguments * `origin`: Signed by the coldkey that owns `hotkey` (or its `BasketTrading` proxy). * `hotkey`: The root-registered validator whose basket to rebalance. * `origin_netuid`: Subnet to sell out of (root = the TAO slot). * `destination_netuid`: Subnet to buy into (root = the TAO slot). * `amount`: Alpha of `origin_netuid` to sell (TAO at 1:1 when origin is root). * `min_amount_out`: Least amount the buy leg must credit to the destination holding, in `destination_netuid` alpha (rao of TAO when the destination is root), after fees. `0` sets no floor; the configured protocol band still applies.  # Events * `BasketSwapped`: On success, with the amounts on both legs.  # Errors * `BasketTradingDisabled`, `BasketTradingFrozen`: Gated off. * `BasketSameSubnet`: Origin equals destination. * `NonAssociatedColdKey`: Caller does not own `hotkey`. * `HotKeyNotRegisteredInSubNet`: `hotkey` is not on root. * `NotEnoughStakeToWithdraw`: The fund holds less than `amount` on origin. * `SlippageTooHigh`: A leg could not fill within the configured price band. * `BasketMinOutNotMet`: The buy leg credited less than `min_amount_out`. * `BasketTurnoverBudgetExceeded`: The trade exceeds what the fund's turnover bucket holds. * `BasketLiquidityCapExceeded`: The destination holding would exceed the liquidity cap. * `BasketConcentrationCapExceeded`: The destination would exceed the concentration cap."
        return Call('SubtensorModule', 'swap_basket', {'hotkey': hotkey, 'origin_netuid': origin_netuid, 'destination_netuid': destination_netuid, 'amount': amount, 'min_amount_out': min_amount_out})

    @staticmethod
    def swap_basket_many(hotkey: 'AccountId32', legs: 'BoundedVec') -> Call:
        'Rebalance several legs of one validator basket atomically.  Pending dividend deposits are flushed once and the basket is valued once. Each leg then applies the same ownership, availability, slippage, turnover, liquidity, concentration, and caller-floor checks as [`Pallet::swap_basket`]. A failed leg rolls back every trade leg in this call; the preceding dividend flush remains settled, matching the failure behavior of the single-leg call.  Each tuple is `(origin_netuid, destination_netuid, amount, min_amount_out)`.'
        return Call('SubtensorModule', 'swap_basket_many', {'hotkey': hotkey, 'legs': legs})

    @staticmethod
    def swap_coldkey(destination_coldkey: 'AccountId32') -> Call:
        "Swaps the signing coldkey to `destination_coldkey` after charging the key swap cost.  The required field name differs from the former Root-only call so legacy named arguments fail to encode instead of changing which coldkey is swapped.  Moves the coldkey's balance, stake, locks, subnets and hotkeys in one call.  The `ColdkeySwapped` event is emitted on successful swap."
        return Call('SubtensorModule', 'swap_coldkey', {'destination_coldkey': destination_coldkey})

    @staticmethod
    def swap_coldkey_announced(new_coldkey: 'AccountId32') -> Call:
        'Performs a coldkey swap if an announcement has been made.  The dispatch origin of this call must be the original coldkey that made the announcement.  * `new_coldkey`: The new coldkey to swap to. It must match the legacy destination hash or the V2 destination-and-policy commitment.  The `ColdkeySwapped` event is emitted on successful swap.'
        return Call('SubtensorModule', 'swap_coldkey_announced', {'new_coldkey': new_coldkey})

    @staticmethod
    def swap_hotkey(hotkey: 'AccountId32', new_hotkey: 'AccountId32', netuid: 'Any') -> Call:
        'The extrinsic for user to change its hotkey in subnet or all subnets.  # Arguments * `origin`: The origin of the transaction (must be signed by the coldkey). * `hotkey`: The old hotkey to be swapped. * `new_hotkey`: The new hotkey to replace the old one. * `netuid`: Optional subnet ID. If `Some`, swap only on that subnet; if `None`, swap on all subnets.'
        return Call('SubtensorModule', 'swap_hotkey', {'hotkey': hotkey, 'new_hotkey': new_hotkey, 'netuid': netuid})

    @staticmethod
    def swap_hotkey_v2(hotkey: 'AccountId32', new_hotkey: 'AccountId32', netuid: 'Any', keep_stake: 'bool') -> Call:
        'The extrinsic for user to change its hotkey in subnet or all subnets. This extrinsic is similar to swap_hotkey, but with keep_stake parameter bo be able to keep the stake when swapping a root key to a child key  # Arguments * `origin`: The origin of the transaction (must be signed by the coldkey). * `hotkey`: The old hotkey to be swapped. * `new_hotkey`: The new hotkey to replace the old one. * `netuid`: Optional subnet ID. If `Some`, swap only on that subnet; if `None`, swap on all subnets. * `keep_stake`: If `true`, stake remains on the old hotkey and the rest metadata is transferred to the new hotkey.'
        return Call('SubtensorModule', 'swap_hotkey_v2', {'hotkey': hotkey, 'new_hotkey': new_hotkey, 'netuid': netuid, 'keep_stake': keep_stake})

    @staticmethod
    def swap_stake(hotkey: 'AccountId32', origin_netuid: 'NetUid', destination_netuid: 'NetUid', alpha_amount: 'AlphaBalance') -> Call:
        'Swaps a specified amount of stake from one subnet to another, while keeping the same coldkey and hotkey.  # Arguments * `origin`: The origin of the transaction, which must be signed by the coldkey that owns the `hotkey`. * `hotkey`: The hotkey whose stake is being swapped. * `origin_netuid`: The network/subnet ID from which stake is removed. * `destination_netuid`: The network/subnet ID to which stake is added. * `alpha_amount`: The amount of stake to swap. `AlphaBalance::MAX` means the live origin position at execution.  # Errors * `BadOrigin`: The transaction is not signed. * `SameNetuid`: `origin_netuid` and `destination_netuid` are the same. * `SubnetNotExists`: Either `origin_netuid` or `destination_netuid` does not exist. * `SubtokenDisabled`: The subtoken is disabled on the origin or destination subnet. * `HotKeyAccountNotExists`: The `hotkey` account does not exist. * `NotEnoughStakeToWithdraw`: The `(coldkey, hotkey, origin_netuid)` position has less stake than `alpha_amount`. * `InsufficientLiquidity`: The swap simulation on the origin subnet fails. * `AmountTooLow`: The TAO-equivalent of the swap is below the minimum stake requirement. * `StakeUnavailable`: The remaining stake would not cover the locked amount on the origin subnet.  # Events May emit a `StakeSwapped` event on success.'
        return Call('SubtensorModule', 'swap_stake', {'hotkey': hotkey, 'origin_netuid': origin_netuid, 'destination_netuid': destination_netuid, 'alpha_amount': alpha_amount})

    @staticmethod
    def swap_stake_limit(hotkey: 'AccountId32', origin_netuid: 'NetUid', destination_netuid: 'NetUid', alpha_amount: 'AlphaBalance', limit_price: 'TaoBalance', allow_partial: 'bool') -> Call:
        'Swaps a specified amount of stake from one subnet to another, while keeping the same coldkey and hotkey.  # Arguments * `origin`: The origin of the transaction, which must be signed by the coldkey that owns the `hotkey`. * `hotkey`: The hotkey whose stake is being swapped. * `origin_netuid`: The network/subnet ID from which stake is removed. * `destination_netuid`: The network/subnet ID to which stake is added. * `alpha_amount`: The amount of stake to swap. `AlphaBalance::MAX` means the live origin position at execution. * `limit_price`: The limit price expressed in units of RAO per one Alpha. * `allow_partial`: Allows partial execution of the amount. If set to false, this becomes fill or kill type of order.  # Errors * `BadOrigin`: The transaction is not signed. * `SameNetuid`: `origin_netuid` and `destination_netuid` are the same. * `SubnetNotExists`: Either `origin_netuid` or `destination_netuid` does not exist. * `SubtokenDisabled`: The subtoken is disabled on the origin or destination subnet. * `HotKeyAccountNotExists`: The `hotkey` account does not exist. * `NotEnoughStakeToWithdraw`: The `(coldkey, hotkey, origin_netuid)` position has less stake than `alpha_amount`. * `InsufficientLiquidity`: The swap simulation on the origin subnet fails. * `AmountTooLow`: The TAO-equivalent of the swap is below the minimum stake requirement. * `SlippageTooHigh`: `allow_partial` is false and the amount would cross the limit price. * `StakeUnavailable`: The remaining stake would not cover the locked amount on the origin subnet.  # Events May emit a `StakeSwapped` event on success.'
        return Call('SubtensorModule', 'swap_stake_limit', {'hotkey': hotkey, 'origin_netuid': origin_netuid, 'destination_netuid': destination_netuid, 'alpha_amount': alpha_amount, 'limit_price': limit_price, 'allow_partial': allow_partial})

    @staticmethod
    def terminate_lease(lease_id: 'u32', hotkey: 'AccountId32') -> Call:
        "Terminate a lease.  The beneficiary can terminate the lease after the end block has passed and get the subnet ownership. The subnet is transferred to the beneficiary and the lease is removed from storage.  **The hotkey must be owned by the beneficiary coldkey.**  # Arguments * `origin`: The signature of the caller's coldkey.  * `lease_id`: The ID of the lease to terminate.  * `hotkey`: The hotkey of the beneficiary to mark as subnet owner hotkey."
        return Call('SubtensorModule', 'terminate_lease', {'lease_id': lease_id, 'hotkey': hotkey})

    @staticmethod
    def transfer_gamma(destination_coldkey: 'AccountId32', origin_hotkey: 'Any', destination_hotkey: 'Any', netuid: 'NetUid', amount: 'GammaBalance') -> Call:
        "Sends exactly `amount` gamma on `netuid` from the signer's balance, or its deposit at `origin_hotkey`, to another coldkey's balance, or its deposit at `destination_hotkey`: at least 0.1 gamma, leaving none or at least as much. A deposit that does not exist opens with no daily spend cap, only at a hotkey no other coldkey owns and while `destination_coldkey` holds fewer than 32 across subnets, its own included, and has no coldkey swap underway. A transfer that empties a source deposit closes it."
        return Call('SubtensorModule', 'transfer_gamma', {'destination_coldkey': destination_coldkey, 'origin_hotkey': origin_hotkey, 'destination_hotkey': destination_hotkey, 'netuid': netuid, 'amount': amount})

    @staticmethod
    def transfer_stake(destination_coldkey: 'AccountId32', hotkey: 'AccountId32', origin_netuid: 'NetUid', destination_netuid: 'NetUid', alpha_amount: 'AlphaBalance') -> Call:
        'Transfers a specified amount of stake from one coldkey to another, optionally across subnets, while keeping the same hotkey.  # Arguments * `origin`: The origin of the transaction, which must be signed by the `origin_coldkey`. * `destination_coldkey`: The coldkey to which the stake is transferred. * `hotkey`: The hotkey associated with the stake. * `origin_netuid`: The network/subnet ID to move stake from. * `destination_netuid`: The network/subnet ID to move stake to (for cross-subnet transfer). * `alpha_amount`: The amount of stake to transfer. `AlphaBalance::MAX` means the live origin position at execution.  # Errors * `BadOrigin`: The transaction is not signed. * `SubnetNotExists`: Either `origin_netuid` or `destination_netuid` does not exist. * `SubtokenDisabled`: The subtoken is disabled on the origin or destination subnet. * `HotKeyAccountNotExists`: The `hotkey` account does not exist. * `NotEnoughStakeToWithdraw`: The `(origin_coldkey, hotkey, origin_netuid)` position has less stake than `alpha_amount`. * `InsufficientLiquidity`: The swap simulation on the origin subnet fails. * `AmountTooLow`: The TAO-equivalent of the transfer is below the minimum stake requirement. * `TransferDisallowed`: Transfers are disabled on the origin or destination subnet. * `StakeUnavailable`: The remaining stake would not cover the locked amount on the origin subnet. * `CannotUseSystemAccount`: The destination coldkey is the protocol-owned basket escrow.  # Events May emit a `StakeTransferred` event on success.'
        return Call('SubtensorModule', 'transfer_stake', {'destination_coldkey': destination_coldkey, 'hotkey': hotkey, 'origin_netuid': origin_netuid, 'destination_netuid': destination_netuid, 'alpha_amount': alpha_amount})

    @staticmethod
    def transfer_stake_and_hotkey(destination_coldkey: 'AccountId32', origin_hotkey: 'AccountId32', destination_hotkey: 'AccountId32', origin_netuid: 'NetUid', destination_netuid: 'NetUid', alpha_amount: 'AlphaBalance') -> Call:
        'Transfers a specified amount of stake from one coldkey to another, landing it on a different hotkey, optionally across subnets.  This is `transfer_stake` generalized to a destination hotkey: it transfers ownership of the position and re-delegates it in one atomic call. Use `transfer_stake` when the hotkey stays the same, and `move_stake` when only the hotkey changes (ownership stays with the signing coldkey).  # Arguments * `origin`: The origin of the transaction, which must be signed by the `origin_coldkey`. * `destination_coldkey`: The coldkey to which the stake is transferred. * `origin_hotkey`: The hotkey the stake currently sits on. * `destination_hotkey`: The hotkey the stake lands on. * `origin_netuid`: The network/subnet ID to move stake from. * `destination_netuid`: The network/subnet ID to move stake to (for cross-subnet transfer). * `alpha_amount`: The amount of stake to transfer. `AlphaBalance::MAX` means the live origin position at execution.  # Errors * `BadOrigin`: The transaction is not signed. * `SubnetNotExists`: Either `origin_netuid` or `destination_netuid` does not exist. * `SubtokenDisabled`: The subtoken is disabled on the origin or destination subnet. * `HotKeyAccountNotExists`: The `origin_hotkey` or `destination_hotkey` account does not exist. * `NotEnoughStakeToWithdraw`: The `(origin_coldkey, origin_hotkey, origin_netuid)` position has less stake than `alpha_amount`. * `InsufficientLiquidity`: The swap simulation on the origin subnet fails. * `AmountTooLow`: The TAO-equivalent of the transfer is below the minimum stake requirement. * `TransferDisallowed`: Transfers are disabled on the origin or destination subnet. * `StakeUnavailable`: The remaining stake would not cover the locked amount on the origin subnet. * `CannotUseSystemAccount`: The destination coldkey is the protocol-owned basket escrow.  # Events May emit a `StakeAndHotkeyTransferred` event on success.'
        return Call('SubtensorModule', 'transfer_stake_and_hotkey', {'destination_coldkey': destination_coldkey, 'origin_hotkey': origin_hotkey, 'destination_hotkey': destination_hotkey, 'origin_netuid': origin_netuid, 'destination_netuid': destination_netuid, 'alpha_amount': alpha_amount})

    @staticmethod
    def trigger_epoch(netuid: 'NetUid') -> Call:
        'Owner-side `trigger_epoch`. Schedules an epoch to fire after `AdminFreezeWindow` blocks. Rate-limited via the existing `OwnerHyperparamUpdate` pattern.'
        return Call('SubtensorModule', 'trigger_epoch', {'netuid': netuid})

    @staticmethod
    def try_associate_hotkey(hotkey: 'AccountId32') -> Call:
        'Attempts to associate a hotkey with a coldkey.  # Arguments * `origin`: The origin of the transaction, which must be signed by the coldkey that owns the `hotkey`. * `hotkey`: The hotkey to associate with the coldkey.  # Note Will charge based on the weight even if the hotkey is already associated with a coldkey.'
        return Call('SubtensorModule', 'try_associate_hotkey', {'hotkey': hotkey})

    @staticmethod
    def unstake_all(hotkey: 'AccountId32') -> Call:
        "The implementation for the extrinsic unstake_all: Removes all stake from a hotkey account across all subnets and adds it onto a coldkey.  # Arguments * `origin`: The signature of the caller's coldkey.  * `hotkey`: The associated hotkey account.  # Events * `StakeRemoved`: On the successfully removing stake from the hotkey account.  # Errors * `NotRegistered`: Thrown if the account we are attempting to unstake from is non existent.  * `NonAssociatedColdKey`: Thrown if the coldkey does not own the hotkey we are unstaking from.  * `NotEnoughStakeToWithdraw`: Thrown if there is not enough stake on the hotkey to withdraw this amount.  * `TxRateLimitExceeded`: Thrown if key has hit transaction rate limit.  The declared weight covers up to [`crate::MAX_UNSTAKE_ALL_LEGS`] positions (one `remove_stake` plus a `StakingHotkeys` walk each) and is refunded to the subnets actually visited and unstaked. Remaining positions stay for a later call so the envelope fits the normal-class block."
        return Call('SubtensorModule', 'unstake_all', {'hotkey': hotkey})

    @staticmethod
    def unstake_all_alpha(hotkey: 'AccountId32') -> Call:
        "The implementation for the extrinsic unstake_all: Removes all stake from a hotkey account across all subnets and adds it onto a coldkey.  # Arguments * `origin`: The signature of the caller's coldkey.  * `hotkey`: The associated hotkey account.  # Events * `StakeRemoved`: On the successfully removing stake from the hotkey account.  # Errors * `NotRegistered`: Thrown if the account we are attempting to unstake from is non existent.  * `NonAssociatedColdKey`: Thrown if the coldkey does not own the hotkey we are unstaking from.  * `NotEnoughStakeToWithdraw`: Thrown if there is not enough stake on the hotkey to withdraw this amount.  * `TxRateLimitExceeded`: Thrown if key has hit transaction rate limit.  The declared weight covers up to [`crate::MAX_UNSTAKE_ALL_LEGS`] positions (one `remove_stake` plus a `StakingHotkeys` walk each) and is refunded to the subnets actually visited and unstaked. Remaining positions stay for a later call so the envelope fits the normal-class block."
        return Call('SubtensorModule', 'unstake_all_alpha', {'hotkey': hotkey})

    @staticmethod
    def update_symbol(netuid: 'NetUid', symbol: 'Any') -> Call:
        'Updates the symbol for a subnet.  # Arguments * `origin`: The origin of the call, which must be the subnet owner or root. * `netuid`: The unique identifier of the subnet on which the symbol is being set. * `symbol`: The symbol to set for the subnet.  # Errors * `BadOrigin`: The transaction is not signed by the subnet owner or root. * `SubnetNotExists`: The subnet identified by `netuid` does not exist. * `SymbolDoesNotExist`: The symbol is not one of the recognized symbols. * `SymbolAlreadyInUse`: The symbol is already in use by another subnet.  # Events Emits a `SymbolUpdated` event on success.'
        return Call('SubtensorModule', 'update_symbol', {'netuid': netuid, 'symbol': symbol})

    @staticmethod
    def withdraw_gamma(hotkey: 'AccountId32', netuid: 'NetUid', amount: 'GammaBalance') -> Call:
        "Moves up to `amount` gamma from the signer's deposit at `hotkey` to its balance on `netuid`: the whole deposit, or at least 0.1 gamma leaving at least as much. A withdrawal that empties the deposit closes it."
        return Call('SubtensorModule', 'withdraw_gamma', {'hotkey': hotkey, 'netuid': netuid, 'amount': amount})


class Utility:
    """Call builders for the Utility pallet."""

    @staticmethod
    def as_derivative(index: 'u16', call: 'RuntimeCall') -> Call:
        'Send a call through an indexed pseudonym of the sender.  Filter from origin are passed along. The call will be dispatched with an origin which use the same filter as the origin of this call.  NOTE: If you need to ensure that any account-based filtering is not honored (i.e. because you expect `proxy` to have been used prior in the call stack and you do not want the call restrictions to apply to any sub-accounts), then use `as_multi_threshold_1` in the Multisig pallet instead.  NOTE: Prior to version *12, this was called `as_limited_sub`.  The dispatch origin for this call must be _Signed_.'
        return Call('Utility', 'as_derivative', {'index': index, 'call': call})

    @staticmethod
    def as_protected_derivative(index: 'u16', call: 'RuntimeCall') -> Call:
        'Dispatch from the ordinary derivative address after establishing its permanent protection. A failed inner call rolls back fresh registration and child state, while any previously registered protection remains.'
        return Call('Utility', 'as_protected_derivative', {'index': index, 'call': call})

    @staticmethod
    def as_safe_derivative(index: 'u16', call: 'RuntimeCall') -> Call:
        "Dispatch from a full-width off-curve derivative account.  This uses a separate address domain and preserves the incoming origin's call filters. It requires no registration or protection deposit; the parent's authorization and explicit delegations remain authoritative."
        return Call('Utility', 'as_safe_derivative', {'index': index, 'call': call})

    @staticmethod
    def batch(calls: 'Any') -> Call:
        'Send a batch of dispatch calls.  May be called from any origin except `None`.  - `calls`: The calls to be dispatched from the same origin. The number of call must not exceed the constant: `batched_calls_limit` (available in constant metadata).  If origin is root then the calls are dispatched without checking origin filter. (This includes bypassing `frame_system::Config::BaseCallFilter`).  ## Complexity - O(C) where C is the number of calls to be batched.  This will return `Ok` in all circumstances. To determine the success of the batch, an event is deposited. If a call failed and the batch was interrupted, then the `BatchInterrupted` event is deposited, along with the number of successful calls made and the error of the failed call. If all were successful, then the `BatchCompleted` event is deposited.'
        return Call('Utility', 'batch', {'calls': calls})

    @staticmethod
    def batch_all(calls: 'Any') -> Call:
        'Send a batch of dispatch calls and atomically execute them. The whole transaction will rollback and fail if any of the calls failed.  May be called from any origin except `None`.  - `calls`: The calls to be dispatched from the same origin. The number of call must not exceed the constant: `batched_calls_limit` (available in constant metadata).  If origin is root then the calls are dispatched without checking origin filter. (This includes bypassing `frame_system::Config::BaseCallFilter`).  ## Complexity - O(C) where C is the number of calls to be batched.'
        return Call('Utility', 'batch_all', {'calls': calls})

    @staticmethod
    def dispatch_as(as_origin: 'OriginCaller', call: 'RuntimeCall') -> Call:
        'Dispatches a function call with a provided origin.  The dispatch origin for this call must be _Root_.  ## Complexity - O(1).'
        return Call('Utility', 'dispatch_as', {'as_origin': as_origin, 'call': call})

    @staticmethod
    def dispatch_as_fallible(as_origin: 'OriginCaller', call: 'RuntimeCall') -> Call:
        'Dispatches a function call with a provided origin.  Almost the same as [`Pallet::dispatch_as`] but forwards any error of the inner call.  The dispatch origin for this call must be _Root_.'
        return Call('Utility', 'dispatch_as_fallible', {'as_origin': as_origin, 'call': call})

    @staticmethod
    def force_batch(calls: 'Any') -> Call:
        "Send a batch of dispatch calls. Unlike `batch`, it allows errors and won't interrupt.  May be called from any origin except `None`.  - `calls`: The calls to be dispatched from the same origin. The number of call must not exceed the constant: `batched_calls_limit` (available in constant metadata).  If origin is root then the calls are dispatch without checking origin filter. (This includes bypassing `frame_system::Config::BaseCallFilter`).  ## Complexity - O(C) where C is the number of calls to be batched."
        return Call('Utility', 'force_batch', {'calls': calls})

    @staticmethod
    def if_else(main: 'RuntimeCall', fallback: 'RuntimeCall') -> Call:
        'Dispatch a fallback call in the event the main call fails to execute. May be called from any origin except `None`.  This function first attempts to dispatch the `main` call. If the `main` call fails, the `fallback` is attemted. if the fallback is successfully dispatched, the weights of both calls are accumulated and an event containing the main call error is deposited.  In the event of a fallback failure the whole call fails with the weights returned.  - `main`: The main call to be dispatched. This is the primary action to execute. - `fallback`: The fallback call to be dispatched in case the `main` call fails.  ## Dispatch Logic - If the origin is `root`, both the main and fallback calls are executed without applying any origin filters. - If the origin is not `root`, the origin filter is applied to both the `main` and `fallback` calls.  ## Use Case - Some use cases might involve submitting a `batch` type call in either main, fallback or both.'
        return Call('Utility', 'if_else', {'main': main, 'fallback': fallback})

    @staticmethod
    def with_weight(call: 'RuntimeCall', weight: 'Weight') -> Call:
        'Dispatch a function call with a specified weight.  This function does not check the weight of the call, and instead allows the Root origin to specify the weight of the call.  The dispatch origin for this call must be _Root_.'
        return Call('Utility', 'with_weight', {'call': call, 'weight': weight})


class Sudo:
    """Call builders for the Sudo pallet."""

    @staticmethod
    def remove_key() -> Call:
        'Permanently removes the sudo key.  **This cannot be un-done.**'
        return Call('Sudo', 'remove_key', {})

    @staticmethod
    def set_key(new: 'MultiAddress') -> Call:
        'Authenticates the current sudo key and sets the given AccountId (`new`) as the new sudo key.'
        return Call('Sudo', 'set_key', {'new': new})

    @staticmethod
    def sudo(call: 'RuntimeCall') -> Call:
        'Authenticates the sudo key and dispatches a function call with `Root` origin.'
        return Call('Sudo', 'sudo', {'call': call})

    @staticmethod
    def sudo_as(who: 'MultiAddress', call: 'RuntimeCall') -> Call:
        'Authenticates the sudo key and dispatches a function call with `Signed` origin from a given account.  The dispatch origin for this call must be _Signed_.'
        return Call('Sudo', 'sudo_as', {'who': who, 'call': call})

    @staticmethod
    def sudo_unchecked_weight(call: 'RuntimeCall', weight: 'Weight') -> Call:
        'Authenticates the sudo key and dispatches a function call with `Root` origin. This function does not check the weight of the call, and instead allows the Sudo user to specify the weight of the call.  The dispatch origin for this call must be _Signed_.'
        return Call('Sudo', 'sudo_unchecked_weight', {'call': call, 'weight': weight})


class Multisig:
    """Call builders for the Multisig pallet."""

    @staticmethod
    def approve_as_multi(threshold: 'u16', other_signatories: 'Any', maybe_timepoint: 'Any', call_hash: 'Any', max_weight: 'Weight') -> Call:
        'Register approval for a dispatch to be made from a deterministic composite account if approved by a total of `threshold - 1` of `other_signatories`.  Payment: `DepositBase` will be reserved if this is the first approval, plus `threshold` times `DepositFactor`. It is returned once this dispatch happens or is cancelled.  The dispatch origin for this call must be _Signed_.  - `threshold`: The total number of approvals for this dispatch before it is executed. - `other_signatories`: The accounts (other than the sender) who can approve this dispatch. May not be empty. - `maybe_timepoint`: If this is the first approval, then this must be `None`. If it is not the first approval, then it must be `Some`, with the timepoint (block number and transaction index) of the first approval transaction. - `call_hash`: The hash of the call to be executed.  NOTE: If this is the final approval, you will want to use `as_multi` instead.  ## Complexity - `O(S)`. - Up to one balance-reserve or unreserve operation. - One passthrough operation, one insert, both `O(S)` where `S` is the number of signatories. `S` is capped by `MaxSignatories`, with weight being proportional. - One encode & hash, both of complexity `O(S)`. - Up to one binary search and insert (`O(logS + S)`). - I/O: 1 read `O(S)`, up to 1 mutate `O(S)`. Up to one remove. - One event. - Storage: inserts one item, value size bounded by `MaxSignatories`, with a deposit taken for its lifetime of `DepositBase + threshold * DepositFactor`.'
        return Call('Multisig', 'approve_as_multi', {'threshold': threshold, 'other_signatories': other_signatories, 'maybe_timepoint': maybe_timepoint, 'call_hash': call_hash, 'max_weight': max_weight})

    @staticmethod
    def approve_as_multi_safe(threshold: 'u16', other_signatories: 'Any', maybe_timepoint: 'Any', call_hash: 'Any', max_weight: 'Weight') -> Call:
        'Approve a call hash for the same off-curve composite used by `as_multi_safe`.'
        return Call('Multisig', 'approve_as_multi_safe', {'threshold': threshold, 'other_signatories': other_signatories, 'maybe_timepoint': maybe_timepoint, 'call_hash': call_hash, 'max_weight': max_weight})

    @staticmethod
    def as_multi(threshold: 'u16', other_signatories: 'Any', maybe_timepoint: 'Any', call: 'RuntimeCall', max_weight: 'Weight') -> Call:
        'Register approval for a dispatch to be made from a deterministic composite account if approved by a total of `threshold - 1` of `other_signatories`.  If there are enough, then dispatch the call.  Payment: `DepositBase` will be reserved if this is the first approval, plus `threshold` times `DepositFactor`. It is returned once this dispatch happens or is cancelled.  The dispatch origin for this call must be _Signed_.  - `threshold`: The total number of approvals for this dispatch before it is executed. - `other_signatories`: The accounts (other than the sender) who can approve this dispatch. May not be empty. - `maybe_timepoint`: If this is the first approval, then this must be `None`. If it is not the first approval, then it must be `Some`, with the timepoint (block number and transaction index) of the first approval transaction. - `call`: The call to be executed.  NOTE: Unless this is the final approval, you will generally want to use `approve_as_multi` instead, since it only requires a hash of the call.  Result is equivalent to the dispatched result if `threshold` is exactly `1`. Otherwise on success, result is `Ok` and the result from the interior call, if it was executed, may be found in the deposited `MultisigExecuted` event.  ## Complexity - `O(S + Z + Call)`. - Up to one balance-reserve or unreserve operation. - One passthrough operation, one insert, both `O(S)` where `S` is the number of signatories. `S` is capped by `MaxSignatories`, with weight being proportional. - One call encode & hash, both of complexity `O(Z)` where `Z` is tx-len. - One encode & hash, both of complexity `O(S)`. - Up to one binary search and insert (`O(logS + S)`). - I/O: 1 read `O(S)`, up to 1 mutate `O(S)`. Up to one remove. - One event. - The weight of the `call`. - Storage: inserts one item, value size bounded by `MaxSignatories`, with a deposit taken for its lifetime of `DepositBase + threshold * DepositFactor`.'
        return Call('Multisig', 'as_multi', {'threshold': threshold, 'other_signatories': other_signatories, 'maybe_timepoint': maybe_timepoint, 'call': call, 'max_weight': max_weight})

    @staticmethod
    def as_multi_safe(threshold: 'u16', other_signatories: 'Any', maybe_timepoint: 'Any', call: 'RuntimeCall', max_weight: 'Weight') -> Call:
        'Approve or execute a call using the registration-free off-curve derivation.'
        return Call('Multisig', 'as_multi_safe', {'threshold': threshold, 'other_signatories': other_signatories, 'maybe_timepoint': maybe_timepoint, 'call': call, 'max_weight': max_weight})

    @staticmethod
    def as_multi_threshold_1(other_signatories: 'Any', call: 'RuntimeCall') -> Call:
        'Immediately dispatch a multi-signature call using a single approval from the caller.  The dispatch origin for this call must be _Signed_.  - `other_signatories`: The accounts (other than the sender) who are part of the multi-signature, but do not participate in the approval process. - `call`: The call to be executed.  Result is equivalent to the dispatched result.  ## Complexity O(Z + C) where Z is the length of the call and C its execution weight.'
        return Call('Multisig', 'as_multi_threshold_1', {'other_signatories': other_signatories, 'call': call})

    @staticmethod
    def as_multi_threshold_1_safe(other_signatories: 'Any', call: 'RuntimeCall') -> Call:
        'Dispatch from a full-width off-curve composite. Delegation remains ordinary.'
        return Call('Multisig', 'as_multi_threshold_1_safe', {'other_signatories': other_signatories, 'call': call})

    @staticmethod
    def cancel_as_multi(threshold: 'u16', other_signatories: 'Any', timepoint: 'Timepoint', call_hash: 'Any') -> Call:
        'Cancel a pre-existing, on-going multisig transaction. Any deposit reserved previously for this operation will be unreserved on success.  The dispatch origin for this call must be _Signed_.  - `threshold`: The total number of approvals for this dispatch before it is executed. - `other_signatories`: The accounts (other than the sender) who can approve this dispatch. May not be empty. - `timepoint`: The timepoint (block number and transaction index) of the first approval transaction for this dispatch. - `call_hash`: The hash of the call to be executed.  ## Complexity - `O(S)`. - Up to one balance-reserve or unreserve operation. - One passthrough operation, one insert, both `O(S)` where `S` is the number of signatories. `S` is capped by `MaxSignatories`, with weight being proportional. - One encode & hash, both of complexity `O(S)`. - One event. - I/O: 1 read `O(S)`, one remove. - Storage: removes one item.'
        return Call('Multisig', 'cancel_as_multi', {'threshold': threshold, 'other_signatories': other_signatories, 'timepoint': timepoint, 'call_hash': call_hash})

    @staticmethod
    def cancel_as_multi_safe(threshold: 'u16', other_signatories: 'Any', timepoint: 'Timepoint', call_hash: 'Any') -> Call:
        'Cancel only an operation created with the off-curve derivation.'
        return Call('Multisig', 'cancel_as_multi_safe', {'threshold': threshold, 'other_signatories': other_signatories, 'timepoint': timepoint, 'call_hash': call_hash})

    @staticmethod
    def poke_deposit(threshold: 'u16', other_signatories: 'Any', call_hash: 'Any') -> Call:
        'Poke the deposit reserved for an existing multisig operation.  The dispatch origin for this call must be _Signed_ and must be the original depositor of the multisig operation.  The transaction fee is waived if the deposit amount has changed.  - `threshold`: The total number of approvals needed for this multisig. - `other_signatories`: The accounts (other than the sender) who are part of the multisig. - `call_hash`: The hash of the call this deposit is reserved for.  Emits `DepositPoked` if successful.'
        return Call('Multisig', 'poke_deposit', {'threshold': threshold, 'other_signatories': other_signatories, 'call_hash': call_hash})

    @staticmethod
    def poke_deposit_safe(threshold: 'u16', other_signatories: 'Any', call_hash: 'Any') -> Call:
        "Adjust an existing off-curve operation's ordinary multisig deposit."
        return Call('Multisig', 'poke_deposit_safe', {'threshold': threshold, 'other_signatories': other_signatories, 'call_hash': call_hash})


class Preimage:
    """Call builders for the Preimage pallet."""

    @staticmethod
    def ensure_updated(hashes: 'Any') -> Call:
        'Ensure that the bulk of pre-images is upgraded.  The caller pays no fee if at least 90% of pre-images were successfully updated.'
        return Call('Preimage', 'ensure_updated', {'hashes': hashes})

    @staticmethod
    def note_preimage(bytes: 'Any') -> Call:
        'Register a preimage on-chain.  If the preimage was previously requested, no fees or deposits are taken for providing the preimage. Otherwise, a deposit is taken proportional to the size of the preimage.'
        return Call('Preimage', 'note_preimage', {'bytes': bytes})

    @staticmethod
    def request_preimage(hash: 'H256') -> Call:
        'Request a preimage be uploaded to the chain without paying any fees or deposits.  If the preimage requests has already been provided on-chain, we unreserve any deposit a user may have paid, and take the control of the preimage out of their hands.'
        return Call('Preimage', 'request_preimage', {'hash': hash})

    @staticmethod
    def unnote_preimage(hash: 'H256') -> Call:
        'Clear an unrequested preimage from the runtime storage.  If `len` is provided, then it will be a much cheaper operation.  - `hash`: The hash of the preimage to be removed from the store. - `len`: The length of the preimage of `hash`.'
        return Call('Preimage', 'unnote_preimage', {'hash': hash})

    @staticmethod
    def unrequest_preimage(hash: 'H256') -> Call:
        'Clear a previously made request for a preimage.  NOTE: THIS MUST NOT BE CALLED ON `hash` MORE TIMES THAN `request_preimage`.'
        return Call('Preimage', 'unrequest_preimage', {'hash': hash})


class Scheduler:
    """Call builders for the Scheduler pallet."""

    @staticmethod
    def cancel(when: 'u32', index: 'u32') -> Call:
        'Cancel an anonymously scheduled task.'
        return Call('Scheduler', 'cancel', {'when': when, 'index': index})

    @staticmethod
    def cancel_named(id: 'Any') -> Call:
        'Cancel a named scheduled task.'
        return Call('Scheduler', 'cancel_named', {'id': id})

    @staticmethod
    def cancel_retry(task: 'Any') -> Call:
        'Removes the retry configuration of a task.'
        return Call('Scheduler', 'cancel_retry', {'task': task})

    @staticmethod
    def cancel_retry_named(id: 'Any') -> Call:
        'Cancel the retry configuration of a named task.'
        return Call('Scheduler', 'cancel_retry_named', {'id': id})

    @staticmethod
    def schedule(when: 'u32', maybe_periodic: 'Any', priority: 'u8', call: 'RuntimeCall') -> Call:
        'Anonymously schedule a task.'
        return Call('Scheduler', 'schedule', {'when': when, 'maybe_periodic': maybe_periodic, 'priority': priority, 'call': call})

    @staticmethod
    def schedule_after(after: 'u32', maybe_periodic: 'Any', priority: 'u8', call: 'RuntimeCall') -> Call:
        'Anonymously schedule a task after a delay.'
        return Call('Scheduler', 'schedule_after', {'after': after, 'maybe_periodic': maybe_periodic, 'priority': priority, 'call': call})

    @staticmethod
    def schedule_named(id: 'Any', when: 'u32', maybe_periodic: 'Any', priority: 'u8', call: 'RuntimeCall') -> Call:
        'Schedule a named task.'
        return Call('Scheduler', 'schedule_named', {'id': id, 'when': when, 'maybe_periodic': maybe_periodic, 'priority': priority, 'call': call})

    @staticmethod
    def schedule_named_after(id: 'Any', after: 'u32', maybe_periodic: 'Any', priority: 'u8', call: 'RuntimeCall') -> Call:
        'Schedule a named task after a delay.'
        return Call('Scheduler', 'schedule_named_after', {'id': id, 'after': after, 'maybe_periodic': maybe_periodic, 'priority': priority, 'call': call})

    @staticmethod
    def set_retry(task: 'Any', retries: 'u8', period: 'u32') -> Call:
        "Set a retry configuration for a task so that, in case its scheduled run fails, it will be retried after `period` blocks, for a total amount of `retries` retries or until it succeeds.  Tasks which need to be scheduled for a retry are still subject to weight metering and agenda space, same as a regular task. If a periodic task fails, it will be scheduled normally while the task is retrying.  Tasks scheduled as a result of a retry for a periodic task are unnamed, non-periodic clones of the original task. Their retry configuration will be derived from the original task's configuration, but will have a lower value for `remaining` than the original `total_retries`."
        return Call('Scheduler', 'set_retry', {'task': task, 'retries': retries, 'period': period})

    @staticmethod
    def set_retry_named(id: 'Any', retries: 'u8', period: 'u32') -> Call:
        "Set a retry configuration for a named task so that, in case its scheduled run fails, it will be retried after `period` blocks, for a total amount of `retries` retries or until it succeeds.  Tasks which need to be scheduled for a retry are still subject to weight metering and agenda space, same as a regular task. If a periodic task fails, it will be scheduled normally while the task is retrying.  Tasks scheduled as a result of a retry for a periodic task are unnamed, non-periodic clones of the original task. Their retry configuration will be derived from the original task's configuration, but will have a lower value for `remaining` than the original `total_retries`."
        return Call('Scheduler', 'set_retry_named', {'id': id, 'retries': retries, 'period': period})


class Proxy:
    """Call builders for the Proxy pallet."""

    @staticmethod
    def add_proxy(delegate: 'MultiAddress', proxy_type: 'ProxyType', delay: 'u32') -> Call:
        'Register a proxy account for the sender that is able to make calls on its behalf.  The dispatch origin for this call must be _Signed_.  Parameters: - `proxy`: The account that the `caller` would like to make a proxy. - `proxy_type`: The permissions allowed for this proxy account. - `delay`: The announcement period required of the initial proxy. Will generally be zero.'
        return Call('Proxy', 'add_proxy', {'delegate': delegate, 'proxy_type': proxy_type, 'delay': delay})

    @staticmethod
    def announce(real: 'MultiAddress', call_hash: 'H256') -> Call:
        'Publish the hash of a proxy-call that will be made in the future.  This must be called some number of blocks before the corresponding `proxy` is attempted if the delay associated with the proxy relationship is greater than zero.  No more than `MaxPending` announcements may be made at any one time.  This will take a deposit of `AnnouncementDepositFactor` as well as `AnnouncementDepositBase` if there are no other pending announcements.  The dispatch origin for this call must be _Signed_ and a proxy of `real`.  Parameters: - `real`: The account that the proxy will make a call on behalf of. - `call_hash`: The hash of the call to be made by the `real` account.'
        return Call('Proxy', 'announce', {'real': real, 'call_hash': call_hash})

    @staticmethod
    def create_protected_pure(proxy_type: 'ProxyType', delay: 'u32', index: 'u16') -> Call:
        'Create a pure proxy and its permanent protection in one transaction. Its address derivation is identical to `create_pure`.'
        return Call('Proxy', 'create_protected_pure', {'proxy_type': proxy_type, 'delay': delay, 'index': index})

    @staticmethod
    def create_pure(proxy_type: 'ProxyType', delay: 'u32', index: 'u16') -> Call:
        "Spawn a fresh new account that is guaranteed to be otherwise inaccessible, and initialize it with a proxy of `proxy_type` for `origin` sender.  Requires a `Signed` origin.  - `proxy_type`: The type of the proxy that the sender will be registered as over the new account. This will almost always be the most permissive `ProxyType` possible to allow for maximum flexibility. - `index`: A disambiguation index, in case this is called multiple times in the same transaction (e.g. with `utility::batch`). Unless you're using `batch` you probably just want to use `0`. - `delay`: The announcement period required of the initial proxy. Will generally be zero.  Fails with `Duplicate` if this has already been called in this transaction, from the same sender, with the same parameters.  Fails if there are insufficient funds to pay for deposit."
        return Call('Proxy', 'create_pure', {'proxy_type': proxy_type, 'delay': delay, 'index': index})

    @staticmethod
    def create_safe_pure(proxy_type: 'ProxyType', delay: 'u32', index: 'u16') -> Call:
        'Create a pure proxy with a full-width off-curve account identifier.  The ordinary proxy deposit applies. No account registration or protection deposit is created, and normal proxy permissions apply.'
        return Call('Proxy', 'create_safe_pure', {'proxy_type': proxy_type, 'delay': delay, 'index': index})

    @staticmethod
    def kill_pure(spawner: 'MultiAddress', proxy_type: 'ProxyType', index: 'u16', height: 'Any', ext_index: 'Any') -> Call:
        'Removes a previously spawned pure proxy.  WARNING: **All access to this account will be lost.** Any funds held in it will be inaccessible.  Requires a `Signed` origin, and the sender account must have been created by a call to `create_pure` with corresponding parameters.  - `spawner`: The account that originally called `create_pure` to create this account. - `index`: The disambiguation index originally passed to `create_pure`. Probably `0`. - `proxy_type`: The proxy type originally passed to `create_pure`. - `height`: The height of the chain when the call to `create_pure` was processed. - `ext_index`: The extrinsic index in which the call to `create_pure` was processed.  Fails with `NoPermission` in case the caller is not a previously created pure account whose `create_pure` call has corresponding parameters.'
        return Call('Proxy', 'kill_pure', {'spawner': spawner, 'proxy_type': proxy_type, 'index': index, 'height': height, 'ext_index': ext_index})

    @staticmethod
    def kill_safe_pure(spawner: 'MultiAddress', proxy_type: 'ProxyType', index: 'u16', height: 'Any', ext_index: 'Any') -> Call:
        'Remove a safe pure proxy and refund its ordinary proxy deposit.  The supplied creation parameters must reconstruct the signed account. As with `kill_pure`, remaining funds become inaccessible after removal.'
        return Call('Proxy', 'kill_safe_pure', {'spawner': spawner, 'proxy_type': proxy_type, 'index': index, 'height': height, 'ext_index': ext_index})

    @staticmethod
    def poke_deposit() -> Call:
        'Poke / Adjust deposits made for proxies and announcements based on current values. This can be used by accounts to possibly lower their locked amount.  The dispatch origin for this call must be _Signed_.  The transaction fee is waived if the deposit amount has changed.  Emits `DepositPoked` if successful.'
        return Call('Proxy', 'poke_deposit', {})

    @staticmethod
    def proxy(real: 'MultiAddress', force_proxy_type: 'Any', call: 'RuntimeCall') -> Call:
        'Dispatch the given `call` from an account that the sender is authorised for through `add_proxy`.  The dispatch origin for this call must be _Signed_.  Parameters: - `real`: The account that the proxy will make a call on behalf of. - `force_proxy_type`: Specify the exact proxy type to be used and checked for this call. - `call`: The call to be made by the `real` account.'
        return Call('Proxy', 'proxy', {'real': real, 'force_proxy_type': force_proxy_type, 'call': call})

    @staticmethod
    def proxy_announced(delegate: 'MultiAddress', real: 'MultiAddress', force_proxy_type: 'Any', call: 'RuntimeCall') -> Call:
        'Dispatch the given `call` from an account that the sender is authorized for through `add_proxy`.  Removes any corresponding announcement(s).  The dispatch origin for this call must be _Signed_.  Parameters: - `real`: The account that the proxy will make a call on behalf of. - `force_proxy_type`: Specify the exact proxy type to be used and checked for this call. - `call`: The call to be made by the `real` account.'
        return Call('Proxy', 'proxy_announced', {'delegate': delegate, 'real': real, 'force_proxy_type': force_proxy_type, 'call': call})

    @staticmethod
    def reject_announcement(delegate: 'MultiAddress', call_hash: 'H256') -> Call:
        'Remove the given announcement of a delegate.  May be called by a target (proxied) account to remove a call that one of their delegates (`delegate`) has announced they want to execute. The deposit is returned.  The dispatch origin for this call must be _Signed_.  Parameters: - `delegate`: The account that previously announced the call. - `call_hash`: The hash of the call to be made.'
        return Call('Proxy', 'reject_announcement', {'delegate': delegate, 'call_hash': call_hash})

    @staticmethod
    def remove_announcement(real: 'MultiAddress', call_hash: 'H256') -> Call:
        'Remove a given announcement.  May be called by a proxy account to remove a call they previously announced and return the deposit.  The dispatch origin for this call must be _Signed_.  Parameters: - `real`: The account that the proxy will make a call on behalf of. - `call_hash`: The hash of the call to be made by the `real` account.'
        return Call('Proxy', 'remove_announcement', {'real': real, 'call_hash': call_hash})

    @staticmethod
    def remove_proxies() -> Call:
        'Unregister all proxy accounts for the sender.  The dispatch origin for this call must be _Signed_.  WARNING: This may be called on accounts created by `create_pure`, however if done, then the unreserved fees will be inaccessible. **All access to this account will be lost.**'
        return Call('Proxy', 'remove_proxies', {})

    @staticmethod
    def remove_proxy(delegate: 'MultiAddress', proxy_type: 'ProxyType', delay: 'u32') -> Call:
        'Unregister a proxy account for the sender.  The dispatch origin for this call must be _Signed_.  Parameters: - `proxy`: The account that the `caller` would like to remove as a proxy. - `proxy_type`: The permissions currently enabled for the removed proxy account.'
        return Call('Proxy', 'remove_proxy', {'delegate': delegate, 'proxy_type': proxy_type, 'delay': delay})

    @staticmethod
    def set_real_pays_fee(delegate: 'MultiAddress', pays_fee: 'bool') -> Call:
        'Set whether the real account pays transaction fees for proxy calls made by a specific delegate.  The dispatch origin for this call must be _Signed_ and must be the real (delegator) account that has an existing proxy relationship with the delegate.  Parameters: - `delegate`: The proxy account for which to set the fee payment preference. - `pays_fee`: If `true`, the real account will pay fees for proxy calls made by this delegate. If `false`, the delegate pays (default behavior).'
        return Call('Proxy', 'set_real_pays_fee', {'delegate': delegate, 'pays_fee': pays_fee})


class Commitments:
    """Call builders for the Commitments pallet."""

    @staticmethod
    def set_commitment(netuid: 'NetUid', info: 'CommitmentInfo') -> Call:
        'Set the commitment for a given netuid'
        return Call('Commitments', 'set_commitment', {'netuid': netuid, 'info': info})

    @staticmethod
    def set_commitment_to(netuid: 'NetUid', mecid: 'MechId', channel: 'u8', hotkey: 'AccountId32', info: 'CommitmentInfo', max_burn: 'TaoBalance') -> Call:
        'Publish a channel commitment, with the coldkey paying the optional burn.'
        return Call('Commitments', 'set_commitment_to', {'netuid': netuid, 'mecid': mecid, 'channel': channel, 'hotkey': hotkey, 'info': info, 'max_burn': max_burn})

    @staticmethod
    def set_max_space(new_limit: 'u32') -> Call:
        'Sudo-set MaxSpace'
        return Call('Commitments', 'set_max_space', {'new_limit': new_limit})


class AdminUtils:
    """Call builders for the AdminUtils pallet."""

    @staticmethod
    def activate_pq_consensus(aura_from_slot: 'Slot', grandpa_change_delay: 'u32', expected_authorities: 'BoundedVec') -> Call:
        'Schedule the staged PQ authority set for delayed Aura and GRANDPA enactment, verifying an exact match against `expected_authorities` so neither a missing registration nor a leftover registration from an earlier rotation can slip in.'
        return Call('AdminUtils', 'activate_pq_consensus', {'aura_from_slot': aura_from_slot, 'grandpa_change_delay': grandpa_change_delay, 'expected_authorities': expected_authorities})

    @staticmethod
    def cancel_pq_consensus_activation() -> Call:
        'Cancel a pending non-forced PQ activation before Aura enacts or GRANDPA signals.'
        return Call('AdminUtils', 'cancel_pq_consensus_activation', {})

    @staticmethod
    def clear_pq_authority_registrations() -> Call:
        'Clear all staged PQ authority registrations without touching live authorities or accounts.'
        return Call('AdminUtils', 'clear_pq_authority_registrations', {})

    @staticmethod
    def force_activate_pq_consensus(aura_from_slot: 'Slot', grandpa_change_delay: 'u32', median_last_finalized: 'u32', expected_authorities: 'BoundedVec') -> Call:
        'Schedule a forced PQ GRANDPA recovery alongside a coordinated Aura authority update, verifying an exact match against `expected_authorities`.'
        return Call('AdminUtils', 'force_activate_pq_consensus', {'aura_from_slot': aura_from_slot, 'grandpa_change_delay': grandpa_change_delay, 'median_last_finalized': median_last_finalized, 'expected_authorities': expected_authorities})

    @staticmethod
    def register_pq_authority(account: 'AccountId32', aura: 'PqAuthorityId', aura_pop: 'BoundedVec', grandpa: 'PqAuthorityId', grandpa_pop: 'BoundedVec') -> Call:
        'Stage a PQ authority pair and its economic account after real PoP checks.'
        return Call('AdminUtils', 'register_pq_authority', {'account': account, 'aura': aura, 'aura_pop': aura_pop, 'grandpa': grandpa, 'grandpa_pop': grandpa_pop})

    @staticmethod
    def remove_pq_authority(aura: 'PqAuthorityId') -> Call:
        'Remove a single staged PQ authority registration by Aura key without touching live accounts.'
        return Call('AdminUtils', 'remove_pq_authority', {'aura': aura})

    @staticmethod
    def schedule_grandpa_change(next_authorities: 'Any', in_blocks: 'u32', forced: 'Any') -> Call:
        'A public interface for `pallet_grandpa::Pallet::schedule_grandpa_change`.  Schedule a change in the authorities.  The change is applied at the end of the current block, so `in_blocks` must be 0. This keeps the authority set and its set ID consistent in every persisted block state.  If the `forced` parameter is defined, this indicates that the current set has been synchronously determined to be offline. The given block number indicates the median last finalized block number and it should be used as the canon block when starting the new grandpa voter.  No change should be signaled while any change is pending. Returns an error if a change is already pending.'
        return Call('AdminUtils', 'schedule_grandpa_change', {'next_authorities': next_authorities, 'in_blocks': in_blocks, 'forced': forced})

    @staticmethod
    def schedule_legacy_grandpa_change(next_authorities: 'Any', in_blocks: 'u32', forced: 'Any') -> Call:
        'Execute a GRANDPA rotation encoded with the original Ed25519 authority list.'
        return Call('AdminUtils', 'schedule_legacy_grandpa_change', {'next_authorities': next_authorities, 'in_blocks': in_blocks, 'forced': forced})

    @staticmethod
    def sudo_enable_flow_gate() -> Call:
        'Cut over to credited flow, preserving the history collected since upgrade. Clear the cached price bar. Flow ranking uses K directly.'
        return Call('AdminUtils', 'sudo_enable_flow_gate', {})

    @staticmethod
    def sudo_set_activity_cutoff(netuid: 'NetUid', activity_cutoff: 'u16') -> Call:
        'The extrinsic sets the activity cutoff for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the activity cutoff.'
        return Call('AdminUtils', 'sudo_set_activity_cutoff', {'netuid': netuid, 'activity_cutoff': activity_cutoff})

    @staticmethod
    def sudo_set_activity_cutoff_factor(netuid: 'NetUid', factor_milli: 'u32') -> Call:
        'The extrinsic sets the activity-cutoff factor for a subnet, in per-mille (1/1000) of the tempo: the effective cutoff in blocks is `(factor × tempo) / 1000`. Bounded to `[MinActivityCutoffFactorMilli, MaxActivityCutoffFactorMilli]`. It is callable by the subnet owner (rate-limited via `OwnerHyperparamUpdate`, respects the admin freeze window) or the root account (bypasses both). This supersedes the absolute-blocks `sudo_set_activity_cutoff`.'
        return Call('AdminUtils', 'sudo_set_activity_cutoff_factor', {'netuid': netuid, 'factor_milli': factor_milli})

    @staticmethod
    def sudo_set_adjustment_alpha(netuid: 'NetUid', adjustment_alpha: 'u64') -> Call:
        'The extrinsic sets the adjustment alpha for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the adjustment alpha.'
        return Call('AdminUtils', 'sudo_set_adjustment_alpha', {'netuid': netuid, 'adjustment_alpha': adjustment_alpha})

    @staticmethod
    def sudo_set_adjustment_interval(netuid: 'NetUid', adjustment_interval: 'u16') -> Call:
        'The extrinsic sets the adjustment interval for a subnet. It is only callable by the root account, not changeable by the subnet owner. The extrinsic will call the Subtensor pallet to set the adjustment interval.'
        return Call('AdminUtils', 'sudo_set_adjustment_interval', {'netuid': netuid, 'adjustment_interval': adjustment_interval})

    @staticmethod
    def sudo_set_admin_freeze_window(window: 'u16') -> Call:
        'Sets the admin freeze window length (in blocks) at the end of a tempo. Only callable by root.'
        return Call('AdminUtils', 'sudo_set_admin_freeze_window', {'window': window})

    @staticmethod
    def sudo_set_alpha_sigmoid_steepness(netuid: 'NetUid', steepness: 'i16') -> Call:
        '# Arguments * `origin`: The origin of the call, which must be the root account. * `netuid`: The unique identifier for the subnet. * `steepness`: The Steepness for the alpha sigmoid function. (range is 0-int16::MAX, negative values are reserved for future use)  # Errors * `BadOrigin`: If the caller is not the root account. * `SubnetDoesNotExist`: If the specified subnet does not exist. * `NegativeSigmoidSteepness`: If the steepness is negative and the caller is root. # Weight Weight is handled by the `#[pallet::weight]` attribute.'
        return Call('AdminUtils', 'sudo_set_alpha_sigmoid_steepness', {'netuid': netuid, 'steepness': steepness})

    @staticmethod
    def sudo_set_alpha_values(netuid: 'NetUid', alpha_low: 'u16', alpha_high: 'u16') -> Call:
        'Sets values for liquid alpha'
        return Call('AdminUtils', 'sudo_set_alpha_values', {'netuid': netuid, 'alpha_low': alpha_low, 'alpha_high': alpha_high})

    @staticmethod
    def sudo_set_basket_claim_dust(row_cap_rao: 'u64', row_bps: 'u16', slice_rao: 'u64', forfeit_cap_rao: 'u64') -> Call:
        "Sets the four root-claim dust knobs at once. A claim does not sell a fund row whose whole holding is worth less than `min(row_cap_rao, row_bps × anchored NAV)` ([`pallet_subtensor::BasketClaimRowDustCapTao`], [`pallet_subtensor::BasketClaimRowDustBps`]), nor a row where the claimant's own slice is worth less than `slice_rao` ([`pallet_subtensor::BasketClaimSliceDustTao`]), provided that slice is worth at most `forfeit_cap_rao` ([`pallet_subtensor::BasketClaimForfeitCapTao`]) — all at the anchored mark; the skipped slices stay in the fund for the other holders. Zero turns the respective skip off (a zero cap turns every skip off). `row_bps` is at most 10_000 (100%). Declared at four times the sibling one-write basket setter's weight (four writes; a dedicated benchmark exists for CI to measure). Root-only."
        return Call('AdminUtils', 'sudo_set_basket_claim_dust', {'row_cap_rao': row_cap_rao, 'row_bps': row_bps, 'slice_rao': slice_rao, 'forfeit_cap_rao': forfeit_cap_rao})

    @staticmethod
    def sudo_set_basket_concentration_cap(cap: 'u16') -> Call:
        'Sets the basket concentration cap ([`pallet_subtensor::BasketConcentrationCap`]): the largest u16-normalized share (`u16::MAX` = 100%) of fund NAV any single holding may reach through a `swap_basket` buy. A cap of `u16::MAX / 16 + 1` forces traded funds to spread across at least 16 holdings. The check is skipped while fewer subnets exist on chain than the cap demands. Root-only.'
        return Call('AdminUtils', 'sudo_set_basket_concentration_cap', {'cap': cap})

    @staticmethod
    def sudo_set_basket_daily_turnover_cap(cap: 'u16') -> Call:
        "Sets the basket daily turnover budget ([`pallet_subtensor::BasketDailyTurnoverCap`]): the capacity of each fund's `swap_basket` turnover bucket as a u16-normalized share of fund NAV (`u16::MAX` = 100%). The bucket refills over [`pallet_subtensor::BasketTradeRefillBlocks`], so at most one capacity can be traded at any instant. Root-only."
        return Call('AdminUtils', 'sudo_set_basket_daily_turnover_cap', {'cap': cap})

    @staticmethod
    def sudo_set_basket_liquidity_cap(cap: 'u16') -> Call:
        "Sets the basket liquidity cap ([`pallet_subtensor::BasketLiquidityCap`]): the largest u16-normalized share of a subnet's alpha reserve (`u16::MAX` = 100%) a fund may hold on that subnet after a `swap_basket` buy. Bounds the fund's exposure to any one pool's liquidity: with cap `L` the value at risk on a pool with TAO reserve `R` is about `R × L² / (1 + L)`. Root-only."
        return Call('AdminUtils', 'sudo_set_basket_liquidity_cap', {'cap': cap})

    @staticmethod
    def sudo_set_basket_min_trade_tao(min_trade_rao: 'u64') -> Call:
        'Sets the minimum TAO value through each basket trade leg, in rao. Root-only. Zero disables this additional floor; the general staking minimum still applies.'
        return Call('AdminUtils', 'sudo_set_basket_min_trade_tao', {'min_trade_rao': min_trade_rao})

    @staticmethod
    def sudo_set_basket_trade_max_slippage_bps(bps: 'u16') -> Call:
        'Sets the maximum deviation of a `swap_basket` leg from its configured price reference, in basis points. Must be greater than zero and at most 10_000 (100%). Defaults to 200 (2%). Root-only.'
        return Call('AdminUtils', 'sudo_set_basket_trade_max_slippage_bps', {'bps': bps})

    @staticmethod
    def sudo_set_basket_trade_price_reference(reference: 'BasketTradePriceReference') -> Call:
        'Selects the price reference for `swap_basket` leg bounds: the legacy strictest of the slow EMA, fast EMA, and spot (default), or current spot only. Root-only.'
        return Call('AdminUtils', 'sudo_set_basket_trade_price_reference', {'reference': reference})

    @staticmethod
    def sudo_set_basket_trade_refill_blocks(blocks: 'u64') -> Call:
        'Sets the number of blocks over which a `swap_basket` turnover bucket fully refills and destination-pool flow usage decays to zero. Defaults to 7200 blocks; zero is rejected. Root-only.'
        return Call('AdminUtils', 'sudo_set_basket_trade_refill_blocks', {'blocks': blocks})

    @staticmethod
    def sudo_set_basket_trading_enabled(enabled: 'bool') -> Call:
        'Enables or disables validator basket trading (`swap_basket`) network-wide. Defaults OFF. Gates only the trade path: deposits, claims, dividend accrual, and reads are unaffected. Root-only.'
        return Call('AdminUtils', 'sudo_set_basket_trading_enabled', {'enabled': enabled})

    @staticmethod
    def sudo_set_basket_trading_frozen(hotkey: 'AccountId32', frozen: 'bool') -> Call:
        'Freezes or unfreezes basket trading for one validator hotkey ([`pallet_subtensor::BasketTradingFrozen`]), e.g. after a suspected key compromise. A frozen fund still accepts deposits and pays claims. Root-only.'
        return Call('AdminUtils', 'sudo_set_basket_trading_frozen', {'hotkey': hotkey, 'frozen': frozen})

    @staticmethod
    def sudo_set_bonds_moving_average(netuid: 'NetUid', bonds_moving_average: 'u64') -> Call:
        'The extrinsic sets the bonds moving average for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the bonds moving average.'
        return Call('AdminUtils', 'sudo_set_bonds_moving_average', {'netuid': netuid, 'bonds_moving_average': bonds_moving_average})

    @staticmethod
    def sudo_set_bonds_penalty(netuid: 'NetUid', bonds_penalty: 'u16') -> Call:
        'The extrinsic sets the bonds penalty for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the bonds penalty.'
        return Call('AdminUtils', 'sudo_set_bonds_penalty', {'netuid': netuid, 'bonds_penalty': bonds_penalty})

    @staticmethod
    def sudo_set_bonds_reset_enabled(netuid: 'NetUid', enabled: 'bool') -> Call:
        'Enables or disables Bonds Reset for a given subnet.  # Arguments * `origin`: The origin of the call, which must be the root account or subnet owner. * `netuid`: The unique identifier for the subnet. * `enabled`: A boolean flag to enable or disable Bonds Reset.  # Weight This function has a fixed weight of 0 and is classified as an operational transaction that does not incur any fees.'
        return Call('AdminUtils', 'sudo_set_bonds_reset_enabled', {'netuid': netuid, 'enabled': enabled})

    @staticmethod
    def sudo_set_burn_half_life(netuid: 'NetUid', burn_half_life: 'u16') -> Call:
        'Set BurnHalfLife for a subnet. It is only callable by root and subnet owner.'
        return Call('AdminUtils', 'sudo_set_burn_half_life', {'netuid': netuid, 'burn_half_life': burn_half_life})

    @staticmethod
    def sudo_set_burn_increase_mult(netuid: 'NetUid', burn_increase_mult: 'FixedU128') -> Call:
        'Set BurnIncreaseMult for a subnet. It is only callable by root and subnet owner.'
        return Call('AdminUtils', 'sudo_set_burn_increase_mult', {'netuid': netuid, 'burn_increase_mult': burn_increase_mult})

    @staticmethod
    def sudo_set_ck_burn(burn: 'u64') -> Call:
        'Sets the childkey burn for a subnet. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the childkey burn.'
        return Call('AdminUtils', 'sudo_set_ck_burn', {'burn': burn})

    @staticmethod
    def sudo_set_coldkey_swap_announcement_delay(duration: 'u32') -> Call:
        'Sets the announcement delay for coldkey swap.'
        return Call('AdminUtils', 'sudo_set_coldkey_swap_announcement_delay', {'duration': duration})

    @staticmethod
    def sudo_set_coldkey_swap_cost(cost: 'TaoBalance') -> Call:
        'Set the coldkey-swap cost. Zero makes future swaps free.'
        return Call('AdminUtils', 'sudo_set_coldkey_swap_cost', {'cost': cost})

    @staticmethod
    def sudo_set_coldkey_swap_reannouncement_delay(duration: 'u32') -> Call:
        'Sets the coldkey swap reannouncement delay.'
        return Call('AdminUtils', 'sudo_set_coldkey_swap_reannouncement_delay', {'duration': duration})

    @staticmethod
    def sudo_set_collateral_drain_ratio(netuid: 'NetUid', drain_ratio: 'FixedU128') -> Call:
        'Sets the miner collateral drain ratio (k) for a subnet: how much locked collateral is released per alpha of hotkey emission earned (miner incentive and validator dividends). Must be positive, at most 10. Callable by root and subnet owner. Snapshot per miner at registration; changing it never affects already-locked collateral.'
        return Call('AdminUtils', 'sudo_set_collateral_drain_ratio', {'netuid': netuid, 'drain_ratio': drain_ratio})

    @staticmethod
    def sudo_set_collateral_lock_share(netuid: 'NetUid', lock_share: 'u16') -> Call:
        'Sets the miner collateral lock share (p) for a subnet: the share of the registration price that is staked to the registering hotkey and locked as collateral instead of burned. Normalized so `u16::MAX` = 100%; capped at 95% so the burned share stays positive. 0 disables collateral. Callable by root and subnet owner. Applies only to future registrations; standing collateral is never re-priced.'
        return Call('AdminUtils', 'sudo_set_collateral_lock_share', {'netuid': netuid, 'lock_share': lock_share})

    @staticmethod
    def sudo_set_commit_burn_enabled(netuid: 'NetUid', mecid: 'MechId', channel: 'u8', enabled: 'bool') -> Call:
        'Enable or disable the optional burn for one commitment channel.'
        return Call('AdminUtils', 'sudo_set_commit_burn_enabled', {'netuid': netuid, 'mecid': mecid, 'channel': channel, 'enabled': enabled})

    @staticmethod
    def sudo_set_commit_burn_half_life(netuid: 'NetUid', mecid: 'MechId', channel: 'u8', value: 'u16') -> Call:
        'Set the commitment burn half-life in blocks.'
        return Call('AdminUtils', 'sudo_set_commit_burn_half_life', {'netuid': netuid, 'mecid': mecid, 'channel': channel, 'value': value})

    @staticmethod
    def sudo_set_commit_burn_increase_mult(netuid: 'NetUid', mecid: 'MechId', channel: 'u8', value: 'FixedU128') -> Call:
        "Set the commitment burn multiplier, using registration's `[1, 3]` bounds."
        return Call('AdminUtils', 'sudo_set_commit_burn_increase_mult', {'netuid': netuid, 'mecid': mecid, 'channel': channel, 'value': value})

    @staticmethod
    def sudo_set_commit_burn_max(netuid: 'NetUid', mecid: 'MechId', channel: 'u8', value: 'TaoBalance') -> Call:
        'Set the commitment burn ceiling.'
        return Call('AdminUtils', 'sudo_set_commit_burn_max', {'netuid': netuid, 'mecid': mecid, 'channel': channel, 'value': value})

    @staticmethod
    def sudo_set_commit_burn_min(netuid: 'NetUid', mecid: 'MechId', channel: 'u8', value: 'TaoBalance') -> Call:
        'Set the commitment burn floor.'
        return Call('AdminUtils', 'sudo_set_commit_burn_min', {'netuid': netuid, 'mecid': mecid, 'channel': channel, 'value': value})

    @staticmethod
    def sudo_set_commit_reveal_version(version: 'u16') -> Call:
        'Sets the commit-reveal weights version for all subnets'
        return Call('AdminUtils', 'sudo_set_commit_reveal_version', {'version': version})

    @staticmethod
    def sudo_set_commit_reveal_weights_enabled(netuid: 'NetUid', enabled: 'bool') -> Call:
        'The extrinsic enabled/disables commit/reaveal for a given subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the value.'
        return Call('AdminUtils', 'sudo_set_commit_reveal_weights_enabled', {'netuid': netuid, 'enabled': enabled})

    @staticmethod
    def sudo_set_commit_reveal_weights_interval(netuid: 'NetUid', interval: 'u64') -> Call:
        'Sets the commit-reveal weights periods for a specific subnet.  This extrinsic allows the subnet owner or root account to set the duration (in epochs) during which committed weights must be revealed. The commit-reveal mechanism ensures that users commit weights in advance and reveal them only within a specified period.  # Arguments * `origin`: The origin of the call, which must be the subnet owner or the root account. * `netuid`: The unique identifier of the subnet for which the periods are being set. * `periods`: The number of epochs that define the commit-reveal period.  # Errors * `BadOrigin`: If the caller is neither the subnet owner nor the root account. * `SubnetDoesNotExist`: If the specified subnet does not exist.  # Weight Weight is handled by the `#[pallet::weight]` attribute.'
        return Call('AdminUtils', 'sudo_set_commit_reveal_weights_interval', {'netuid': netuid, 'interval': interval})

    @staticmethod
    def sudo_set_default_swap_fee_rate(rate: 'u16') -> Call:
        'Set the global fallback swap fee. Explicit per-subnet rates are unchanged.'
        return Call('AdminUtils', 'sudo_set_default_swap_fee_rate', {'rate': rate})

    @staticmethod
    def sudo_set_default_take(default_take: 'PerU16') -> Call:
        'The extrinsic sets the default take for the network. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the default take.'
        return Call('AdminUtils', 'sudo_set_default_take', {'default_take': default_take})

    @staticmethod
    def sudo_set_difficulty(netuid: 'NetUid', difficulty: 'u64') -> Call:
        'The extrinsic sets the difficulty for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the difficulty.'
        return Call('AdminUtils', 'sudo_set_difficulty', {'netuid': netuid, 'difficulty': difficulty})

    @staticmethod
    def sudo_set_dissolve_network_schedule_duration(duration: 'u32') -> Call:
        'Sets the duration of the dissolve network schedule.  This extrinsic allows the root account to set the duration for the dissolve network schedule. The dissolve network schedule determines how long it takes for a network dissolution operation to complete.  # Arguments * `origin`: The origin of the call, which must be the root account. * `duration`: The new duration for the dissolve network schedule, in number of blocks.  # Errors * `BadOrigin`: If the caller is not the root account.  # Weight Weight is handled by the `#[pallet::weight]` attribute.'
        return Call('AdminUtils', 'sudo_set_dissolve_network_schedule_duration', {'duration': duration})

    @staticmethod
    def sudo_set_ema_price_halving_period(netuid: 'NetUid', ema_halving: 'u64') -> Call:
        '# Arguments * `origin`: The origin of the call, which must be the root account. * `ema_alpha_period`: Number of blocks for EMA price to halve  # Errors * `BadOrigin`: If the caller is not the root account.  # Weight Weight is handled by the `#[pallet::weight]` attribute.'
        return Call('AdminUtils', 'sudo_set_ema_price_halving_period', {'netuid': netuid, 'ema_halving': ema_halving})

    @staticmethod
    def sudo_set_emission_bar_quantile(quantile: 'FixedU128') -> Call:
        'Sets the emission bar quantile (q): the fraction of demand carried by subnets above the emission gate bar. Also forces a bar recompute on the next block so the new quantile takes effect immediately.'
        return Call('AdminUtils', 'sudo_set_emission_bar_quantile', {'quantile': quantile})

    @staticmethod
    def sudo_set_emission_bar_rank(rank: 'u16') -> Call:
        'Sets the emission bar rank (N): when non-zero, the emission gate bar (theta) is pinned to the Nth-largest demand share instead of the q-mass quantile, so the eligible set tracks rank N as the demand distribution shifts. Setting 0 restores quantile mode. Also forces a bar recompute on the next block so the change takes effect immediately.'
        return Call('AdminUtils', 'sudo_set_emission_bar_rank', {'rank': rank})

    @staticmethod
    def sudo_set_emission_gate_exponent(exponent: 'FixedU128') -> Call:
        'Sets the emission gate Hill exponent (h): cliff sharpness at the bar.'
        return Call('AdminUtils', 'sudo_set_emission_gate_exponent', {'exponent': exponent})

    @staticmethod
    def sudo_set_epoch_consensus(netuid: 'NetUid', mode: 'EpochConsensus') -> Call:
        'Selects Yuma or Null reward calculation while preserving epoch scheduling.'
        return Call('AdminUtils', 'sudo_set_epoch_consensus', {'netuid': netuid, 'mode': mode})

    @staticmethod
    def sudo_set_evm_chain_id(chain_id: 'u64') -> Call:
        'Sets the EVM ChainID.  # Arguments * `origin`: The origin of the call, which must be the subnet owner or the root account. * `chainId`: The u64 chain ID  # Errors * `BadOrigin`: If the caller is neither the subnet owner nor the root account.  # Weight Weight is handled by the `#[pallet::weight]` attribute.'
        return Call('AdminUtils', 'sudo_set_evm_chain_id', {'chain_id': chain_id})

    @staticmethod
    def sudo_set_flow_burn_bonus_bps(value: 'u64') -> Call:
        'Set the bonus for gamma, registration burns, alpha burns and recycling in basis points.'
        return Call('AdminUtils', 'sudo_set_flow_burn_bonus_bps', {'value': value})

    @staticmethod
    def sudo_set_flow_cover_cap_bps(value: 'u64') -> Call:
        'Set the scale of the surviving opening debit eligible for cover.'
        return Call('AdminUtils', 'sudo_set_flow_cover_cap_bps', {'value': value})

    @staticmethod
    def sudo_set_flow_decay_rate(blocks: 'u64') -> Call:
        'Set the time constant for credited flow forgetting.'
        return Call('AdminUtils', 'sudo_set_flow_decay_rate', {'blocks': blocks})

    @staticmethod
    def sudo_set_flow_gate_temperature(value: 'FixedU128') -> Call:
        'Set the flow gate temperature in ranks.'
        return Call('AdminUtils', 'sudo_set_flow_gate_temperature', {'value': value})

    @staticmethod
    def sudo_set_flow_lock_bonus_bps(value: 'u64') -> Call:
        'Set the bonus in basis points for TAO atomically bought and locked via `add_stake_and_lock`.'
        return Call('AdminUtils', 'sudo_set_flow_lock_bonus_bps', {'value': value})

    @staticmethod
    def sudo_set_flow_maturity_rate(value: 'u64') -> Call:
        'Set the liquid purchase maturity period in blocks.'
        return Call('AdminUtils', 'sudo_set_flow_maturity_rate', {'value': value})

    @staticmethod
    def sudo_set_flow_pending_cover_bps(value: 'u64') -> Call:
        'Set the weight of pending short covers against open interest.'
        return Call('AdminUtils', 'sudo_set_flow_pending_cover_bps', {'value': value})

    @staticmethod
    def sudo_set_flow_price_liquidity_k(value: 'u64') -> Call:
        'Set the pool-depth emission ramp half-credit constant `K` in rao TAO (0 disables the ramp).'
        return Call('AdminUtils', 'sudo_set_flow_price_liquidity_k', {'value': value})

    @staticmethod
    def sudo_set_flow_price_maturity_lambda(value: 'FixedU128') -> Call:
        'Set the maturity discount strength on emission EMA prices (0 disables it).'
        return Call('AdminUtils', 'sudo_set_flow_price_maturity_lambda', {'value': value})

    @staticmethod
    def sudo_set_flow_short_min_hold(value: 'u64') -> Call:
        'Set the minimum interest duration in blocks on voluntary short close.'
        return Call('AdminUtils', 'sudo_set_flow_short_min_hold', {'value': value})

    @staticmethod
    def sudo_set_gamma_enabled(enabled: 'bool') -> Call:
        'Enables or disables gamma minting network-wide; a subnet also needs its own flag. Root-only.'
        return Call('AdminUtils', 'sudo_set_gamma_enabled', {'enabled': enabled})

    @staticmethod
    def sudo_set_hashed_account_registration_deposit(value: 'TaoBalance') -> Call:
        'Sets the permanent reserve for future classical, PQ, and protected derived account registrations. Existing reserves remain unchanged. Root-only; zero permits registration without a reserve.'
        return Call('AdminUtils', 'sudo_set_hashed_account_registration_deposit', {'value': value})

    @staticmethod
    def sudo_set_hashed_accounts_enabled(enabled: 'bool') -> Call:
        'Enables or disables registration and signing for all hashed SR/ED and fixed/rotating ML-DSA accounts. Ordinary SR/ED signing is unaffected. Root-only. Defaults off. Disabling pauses existing accounts too; their records, generations, EVM aliases and restrictions on alternate authority remain.'
        return Call('AdminUtils', 'sudo_set_hashed_accounts_enabled', {'enabled': enabled})

    @staticmethod
    def sudo_set_hotkey_swap_cost(cost: 'TaoBalance') -> Call:
        'Set the per-subnet hotkey-swap cost. Zero makes future swaps free.'
        return Call('AdminUtils', 'sudo_set_hotkey_swap_cost', {'cost': cost})

    @staticmethod
    def sudo_set_immunity_period(netuid: 'NetUid', immunity_period: 'u16') -> Call:
        'The extrinsic sets the immunity period for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the immunity period.'
        return Call('AdminUtils', 'sudo_set_immunity_period', {'netuid': netuid, 'immunity_period': immunity_period})

    @staticmethod
    def sudo_set_kappa(netuid: 'NetUid', kappa: 'u16') -> Call:
        'The extrinsic sets the kappa for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the kappa.'
        return Call('AdminUtils', 'sudo_set_kappa', {'netuid': netuid, 'kappa': kappa})

    @staticmethod
    def sudo_set_length_fee(parts: 'u32') -> Call:
        'Set native length fee in Perbill parts. Zero disables this component.'
        return Call('AdminUtils', 'sudo_set_length_fee', {'parts': parts})

    @staticmethod
    def sudo_set_liquid_alpha_consensus_mode(netuid: 'NetUid', mode: 'ConsensusMode') -> Call:
        'Sets which consensus values liquid alpha uses for a subnet.'
        return Call('AdminUtils', 'sudo_set_liquid_alpha_consensus_mode', {'netuid': netuid, 'mode': mode})

    @staticmethod
    def sudo_set_liquid_alpha_enabled(netuid: 'NetUid', enabled: 'bool') -> Call:
        'Enables or disables Liquid Alpha for a given subnet.  # Arguments * `origin`: The origin of the call, which must be the root account or subnet owner. * `netuid`: The unique identifier for the subnet. * `enabled`: A boolean flag to enable or disable Liquid Alpha.  # Weight This function has a fixed weight of 0 and is classified as an operational transaction that does not incur any fees.'
        return Call('AdminUtils', 'sudo_set_liquid_alpha_enabled', {'netuid': netuid, 'enabled': enabled})

    @staticmethod
    def sudo_set_lock_reduction_interval(interval: 'u64') -> Call:
        'The extrinsic sets the lock reduction interval for the network. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the lock reduction interval.'
        return Call('AdminUtils', 'sudo_set_lock_reduction_interval', {'interval': interval})

    @staticmethod
    def sudo_set_max_allowed_uids(netuid: 'NetUid', max_allowed_uids: 'u16') -> Call:
        'The extrinsic sets the maximum allowed UIDs for a subnet. It is only callable by the root account and subnet owner. The extrinsic will call the Subtensor pallet to set the maximum allowed UIDs for a subnet.'
        return Call('AdminUtils', 'sudo_set_max_allowed_uids', {'netuid': netuid, 'max_allowed_uids': max_allowed_uids})

    @staticmethod
    def sudo_set_max_allowed_validators(netuid: 'NetUid', max_allowed_validators: 'u16') -> Call:
        'The extrinsic sets the maximum allowed validators for a subnet. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the maximum allowed validators.'
        return Call('AdminUtils', 'sudo_set_max_allowed_validators', {'netuid': netuid, 'max_allowed_validators': max_allowed_validators})

    @staticmethod
    def sudo_set_max_burn(netuid: 'NetUid', max_burn: 'TaoBalance') -> Call:
        'The extrinsic sets the maximum burn for a subnet. It is only callable by root and subnet owner. The extrinsic will call the Subtensor pallet to set the maximum burn.'
        return Call('AdminUtils', 'sudo_set_max_burn', {'netuid': netuid, 'max_burn': max_burn})

    @staticmethod
    def sudo_set_max_difficulty(netuid: 'NetUid', max_difficulty: 'u64') -> Call:
        'The extrinsic sets the maximum difficulty for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the maximum difficulty.'
        return Call('AdminUtils', 'sudo_set_max_difficulty', {'netuid': netuid, 'max_difficulty': max_difficulty})

    @staticmethod
    def sudo_set_max_epochs_per_block(max_epochs_per_block: 'u8') -> Call:
        'Sets the per-block cap on subnet epochs (dynamic tempo throttle).'
        return Call('AdminUtils', 'sudo_set_max_epochs_per_block', {'max_epochs_per_block': max_epochs_per_block})

    @staticmethod
    def sudo_set_max_mechanism_count(max_mechanism_count: 'MechId') -> Call:
        'Sets the global maximum number of mechanisms in a subnet'
        return Call('AdminUtils', 'sudo_set_max_mechanism_count', {'max_mechanism_count': max_mechanism_count})

    @staticmethod
    def sudo_set_max_registrations_per_block(netuid: 'NetUid', max_registrations_per_block: 'u16') -> Call:
        'The extrinsic sets the maximum registrations per block for a subnet. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the maximum registrations per block.'
        return Call('AdminUtils', 'sudo_set_max_registrations_per_block', {'netuid': netuid, 'max_registrations_per_block': max_registrations_per_block})

    @staticmethod
    def sudo_set_max_subnet_emission_share(value: 'u16') -> Call:
        'Set the maximum emission share any single subnet may receive, in basis points (`1..=10_000`; `10_000` = 100% = no cap).'
        return Call('AdminUtils', 'sudo_set_max_subnet_emission_share', {'value': value})

    @staticmethod
    def sudo_set_max_timelocked_commits_per_hotkey(netuid: 'NetUid', max_commits: 'u8') -> Call:
        'Sets the maximum number of timelocked commitments a hotkey may queue in one Yuma subnet mechanism and commit epoch. Zero pauses new admissions; already queued commitments remain eligible to reveal. Root-only.'
        return Call('AdminUtils', 'sudo_set_max_timelocked_commits_per_hotkey', {'netuid': netuid, 'max_commits': max_commits})

    @staticmethod
    def sudo_set_mechanism_count(netuid: 'NetUid', mechanism_count: 'MechId') -> Call:
        'Sets the desired number of mechanisms in a subnet'
        return Call('AdminUtils', 'sudo_set_mechanism_count', {'netuid': netuid, 'mechanism_count': mechanism_count})

    @staticmethod
    def sudo_set_mechanism_emission_split(netuid: 'NetUid', maybe_split: 'Any') -> Call:
        'Sets the emission split between mechanisms in a subnet'
        return Call('AdminUtils', 'sudo_set_mechanism_emission_split', {'netuid': netuid, 'maybe_split': maybe_split})

    @staticmethod
    def sudo_set_min_allowed_uids(netuid: 'NetUid', min_allowed_uids: 'u16') -> Call:
        'The extrinsic sets the minimum allowed UIDs for a subnet. It is only callable by the root account.'
        return Call('AdminUtils', 'sudo_set_min_allowed_uids', {'netuid': netuid, 'min_allowed_uids': min_allowed_uids})

    @staticmethod
    def sudo_set_min_allowed_weights(netuid: 'NetUid', min_allowed_weights: 'u16') -> Call:
        'The extrinsic sets the minimum allowed weights for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the minimum allowed weights.'
        return Call('AdminUtils', 'sudo_set_min_allowed_weights', {'netuid': netuid, 'min_allowed_weights': min_allowed_weights})

    @staticmethod
    def sudo_set_min_burn(netuid: 'NetUid', min_burn: 'TaoBalance') -> Call:
        'The extrinsic sets the minimum burn for a subnet. It is only callable by root and subnet owner. The extrinsic will call the Subtensor pallet to set the minimum burn.'
        return Call('AdminUtils', 'sudo_set_min_burn', {'netuid': netuid, 'min_burn': min_burn})

    @staticmethod
    def sudo_set_min_childkey_take_per_subnet(netuid: 'NetUid', take: 'PerU16') -> Call:
        'The extrinsic sets the minimum childkey take for a subnet. It is callable by root or the subnet owner. The subnet minimum can only make the global minimum stricter.'
        return Call('AdminUtils', 'sudo_set_min_childkey_take_per_subnet', {'netuid': netuid, 'take': take})

    @staticmethod
    def sudo_set_min_delegate_take(take: 'PerU16') -> Call:
        'The extrinsic sets the minimum delegate take. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the minimum delegate take.'
        return Call('AdminUtils', 'sudo_set_min_delegate_take', {'take': take})

    @staticmethod
    def sudo_set_min_difficulty(netuid: 'NetUid', min_difficulty: 'u64') -> Call:
        'The extrinsic sets the minimum difficulty for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the minimum difficulty.'
        return Call('AdminUtils', 'sudo_set_min_difficulty', {'netuid': netuid, 'min_difficulty': min_difficulty})

    @staticmethod
    def sudo_set_min_non_immune_uids(netuid: 'NetUid', min: 'u16') -> Call:
        'Sets the minimum number of non-immortal & non-immune UIDs that must remain in a subnet'
        return Call('AdminUtils', 'sudo_set_min_non_immune_uids', {'netuid': netuid, 'min': min})

    @staticmethod
    def sudo_set_minimum_fee_multiplier(multiplier: 'FixedU128') -> Call:
        'Set the native fee multiplier and update the active multiplier immediately.'
        return Call('AdminUtils', 'sudo_set_minimum_fee_multiplier', {'multiplier': multiplier})

    @staticmethod
    def sudo_set_net_tao_flow_enabled(enabled: 'bool') -> Call:
        'Enables or disables net TAO flow (protocol cost deduction from emission shares). When enabled, emission shares use net flow = user flow - protocol cost. When disabled, emission shares use gross user flow only (current behavior).'
        return Call('AdminUtils', 'sudo_set_net_tao_flow_enabled', {'enabled': enabled})

    @staticmethod
    def sudo_set_network_immunity_period(immunity_period: 'u64') -> Call:
        'The extrinsic sets the immunity period for the network. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the immunity period for the network.'
        return Call('AdminUtils', 'sudo_set_network_immunity_period', {'immunity_period': immunity_period})

    @staticmethod
    def sudo_set_network_min_lock_cost(lock_cost: 'TaoBalance') -> Call:
        'The extrinsic sets the min lock cost for the network. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the min lock cost for the network.'
        return Call('AdminUtils', 'sudo_set_network_min_lock_cost', {'lock_cost': lock_cost})

    @staticmethod
    def sudo_set_network_pow_registration_allowed(netuid: 'NetUid', registration_allowed: 'bool') -> Call:
        'The extrinsic sets the network PoW registration allowed for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the network PoW registration allowed.'
        return Call('AdminUtils', 'sudo_set_network_pow_registration_allowed', {'netuid': netuid, 'registration_allowed': registration_allowed})

    @staticmethod
    def sudo_set_network_rate_limit(rate_limit: 'u64') -> Call:
        'The extrinsic sets the network rate limit for the network. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the network rate limit.'
        return Call('AdminUtils', 'sudo_set_network_rate_limit', {'rate_limit': rate_limit})

    @staticmethod
    def sudo_set_network_registration_allowed(netuid: 'NetUid', registration_allowed: 'bool') -> Call:
        'Enable or disable burned registration independently of PoW. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the network registration allowed.'
        return Call('AdminUtils', 'sudo_set_network_registration_allowed', {'netuid': netuid, 'registration_allowed': registration_allowed})

    @staticmethod
    def sudo_set_nominator_min_required_stake(min_stake: 'u64') -> Call:
        'The extrinsic sets the minimum stake required for nominators. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the minimum stake required for nominators.'
        return Call('AdminUtils', 'sudo_set_nominator_min_required_stake', {'min_stake': min_stake})

    @staticmethod
    def sudo_set_owner_cut_auto_lock_enabled(netuid: 'NetUid', enabled: 'bool') -> Call:
        'Set whether subnet owner cut is auto-locked for a subnet. It is only callable by root and subnet owner.'
        return Call('AdminUtils', 'sudo_set_owner_cut_auto_lock_enabled', {'netuid': netuid, 'enabled': enabled})

    @staticmethod
    def sudo_set_owner_cut_enabled(netuid: 'NetUid', enabled: 'bool') -> Call:
        'Deprecated. Owner cut on/off is now expressed by slot 2 (owner) of the per-subnet emission weight vector: set it to zero to disable the owner cut through [`Call::sudo_set_subnet_emission_weights`]. Always returns `Error::Deprecated`.'
        return Call('AdminUtils', 'sudo_set_owner_cut_enabled', {'netuid': netuid, 'enabled': enabled})

    @staticmethod
    def sudo_set_owner_hparam_rate_limit(epochs: 'u16') -> Call:
        'Sets the owner hyperparameter rate limit in epochs (global multiplier). Only callable by root.'
        return Call('AdminUtils', 'sudo_set_owner_hparam_rate_limit', {'epochs': epochs})

    @staticmethod
    def sudo_set_owner_immune_neuron_limit(netuid: 'NetUid', immune_neurons: 'u16') -> Call:
        'Sets the number of immune owner neurons'
        return Call('AdminUtils', 'sudo_set_owner_immune_neuron_limit', {'netuid': netuid, 'immune_neurons': immune_neurons})

    @staticmethod
    def sudo_set_pool_liquidity_tax_bps(bps: 'u16') -> Call:
        "Sets the annual pool liquidity tax in basis points (default 0 = off). Applied each block to every non-root subnet's TAO and alpha reserves at a matched fraction so the pool price does not change. Root only. `bps` must be at most 5_000."
        return Call('AdminUtils', 'sudo_set_pool_liquidity_tax_bps', {'bps': bps})

    @staticmethod
    def sudo_set_price_gate_enabled(enabled: 'bool') -> Call:
        'Enable or disable the Stage-2 Hill price gate independently of the flow gate.'
        return Call('AdminUtils', 'sudo_set_price_gate_enabled', {'enabled': enabled})

    @staticmethod
    def sudo_set_rao_recycled(netuid: 'NetUid', rao_recycled: 'TaoBalance') -> Call:
        'The extrinsic sets the recycled RAO for a subnet. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the recycled RAO.'
        return Call('AdminUtils', 'sudo_set_rao_recycled', {'netuid': netuid, 'rao_recycled': rao_recycled})

    @staticmethod
    def sudo_set_recycle_or_burn(netuid: 'NetUid', recycle_or_burn: 'RecycleOrBurnEnum') -> Call:
        'Set the behaviour of the "burn" UID(s) for a given subnet. If set to `Burn`, the miner emission sent to the burn UID(s) will be burned. If set to `Recycle`, the miner emission sent to the burn UID(s) will be recycled.  # Arguments * `origin`: The origin of the call, which must be the root account or subnet owner. * `netuid`: The unique identifier for the subnet. * `recycle_or_burn`: The desired behaviour of the "burn" UID(s) for the subnet.'
        return Call('AdminUtils', 'sudo_set_recycle_or_burn', {'netuid': netuid, 'recycle_or_burn': recycle_or_burn})

    @staticmethod
    def sudo_set_rho(netuid: 'NetUid', rho: 'u16') -> Call:
        'The extrinsic sets the rho for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the rho.'
        return Call('AdminUtils', 'sudo_set_rho', {'netuid': netuid, 'rho': rho})

    @staticmethod
    def sudo_set_serving_rate_limit(netuid: 'NetUid', serving_rate_limit: 'u64') -> Call:
        'The extrinsic sets the serving rate limit for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the serving rate limit.'
        return Call('AdminUtils', 'sudo_set_serving_rate_limit', {'netuid': netuid, 'serving_rate_limit': serving_rate_limit})

    @staticmethod
    def sudo_set_sn_owner_hotkey(netuid: 'NetUid', hotkey: 'AccountId32') -> Call:
        'Sets or updates the hotkey account associated with the owner of a specific subnet.  This function allows either the root origin or the current subnet owner to set or update the hotkey for a given subnet. The subnet must already exist. To prevent abuse, the call is rate-limited to once per configured interval (default: one week) per subnet.  # Arguments * `origin`: The dispatch origin of the call. Must be either root or the current owner of the subnet. * `netuid`: The unique identifier of the subnet whose owner hotkey is being set. * `hotkey`: The new hotkey account to associate with the subnet owner.  # Returns * `DispatchResult`: Returns `Ok(())` if the hotkey was successfully set, or an appropriate error otherwise.  # Errors * `Error::SubnetNotExists`: If the specified subnet does not exist. * `Error::TxRateLimitExceeded`: If the function is called more frequently than the allowed rate limit.  # Access Control Only callable by: * Root origin, or * The coldkey account that owns the subnet.  # Storage * Updates [`SubnetOwnerHotkey`] for the given `netuid`. * Reads and updates [`LastRateLimitedBlock`] for rate-limiting. * Reads [`DefaultSetSNOwnerHotkeyRateLimit`] to determine the interval between allowed updates.  # Rate Limiting This function is rate-limited to one call per subnet per interval (e.g., one week).'
        return Call('AdminUtils', 'sudo_set_sn_owner_hotkey', {'netuid': netuid, 'hotkey': hotkey})

    @staticmethod
    def sudo_set_stake_threshold(min_stake: 'u64') -> Call:
        'The extrinsic sets the weights min stake. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the weights min stake.'
        return Call('AdminUtils', 'sudo_set_stake_threshold', {'min_stake': min_stake})

    @staticmethod
    def sudo_set_staker_yield_half_life_blocks(blocks: 'u64') -> Call:
        'Sets the exact EMA half-life (blocks) of the measured alpha-staker yield used by lending shorts (`a = 1 − 2^(−tempo/H)`). Default 50_400 = 7 days. Must be at least 1.'
        return Call('AdminUtils', 'sudo_set_staker_yield_half_life_blocks', {'blocks': blocks})

    @staticmethod
    def sudo_set_start_call_delay(delay: 'u64') -> Call:
        'Sets the delay before a subnet can call start'
        return Call('AdminUtils', 'sudo_set_start_call_delay', {'delay': delay})

    @staticmethod
    def sudo_set_subnet_emission_enabled(netuid: 'NetUid', enabled: 'bool') -> Call:
        'Enables or disables subnet pool-side emission for a subnet.  This does not remove the subnet from emission share calculation and does not change `alpha_out`, owner cut, root proportion, pending server emission, or pending validator emission. It only zeros the pool-side `alpha_in`, `tao_in`, and `excess_tao` chain-buy paths.'
        return Call('AdminUtils', 'sudo_set_subnet_emission_enabled', {'netuid': netuid, 'enabled': enabled})

    @staticmethod
    def sudo_set_subnet_emission_weights(netuid: 'NetUid', uids: 'Any', values: 'Any') -> Call:
        "Sets entries of a subnet's emission weight vector `[burn, recycle, owner, validator, miner]`, each a `u64` share of `u64::MAX`.  `uids` names the slots to write and `values` their new shares; slots that are not named keep their current value, and so do the subnet's gamma shares. The merged vector must satisfy every rule, each of which has its own error: `burn + recycle ≤ 33%`, `0 ≤ owner ≤ 33%` (lease-created subnets `≥ 18%`), `validator ≤ 50%`, `miner ≥ 33%`, and the five slots and the gamma shares must sum to exactly `u64::MAX`.  Root is paid its baseline share of the subnet's emission (what root earns with the default validator share and the global `TaoWeight`) off the top of the validator slot every block, capped at the slot; alpha validators get the rest. The call fails if the new validator share is at or below that baseline right now. Callable by the subnet owner under the configured per-subnet rate limit (the first call is never rate-limited) or root (no rate limit). Both respect the admin freeze window."
        return Call('AdminUtils', 'sudo_set_subnet_emission_weights', {'netuid': netuid, 'uids': uids, 'values': values})

    @staticmethod
    def sudo_set_subnet_emission_weights_rate_limit(rate_limit: 'u64') -> Call:
        "Sets the global per-subnet rate limit for owner updates to the emission weight vector, in blocks. Defaults to 360 (one default tempo). Zero disables the limit. Root remains exempt and each subnet's first owner call is always allowed."
        return Call('AdminUtils', 'sudo_set_subnet_emission_weights_rate_limit', {'rate_limit': rate_limit})

    @staticmethod
    def sudo_set_subnet_emission_weights_v2(netuid: 'NetUid', split: 'BoundedVec') -> Call:
        "Replaces a subnet's whole emission split: the burn, recycle, owner, validator and miner shares and the shares of whitelisted subnets' gamma, each a `u64` share of `u64::MAX`, slots in strictly ascending order. A slot left out is zero.  Every rule of [`Call::sudo_set_subnet_emission_weights`] applies, with the gamma shares counted in the sum. There are at most 16 gamma shares, each at most 10% to a whitelisted subnet with gamma enabled, other than this one. A gamma share that leaves the split moves its unconverted alpha to the subnet's miners. Callable by the subnet owner, under the same rate limit as [`Call::sudo_set_subnet_emission_weights`], or root; both respect the admin freeze window."
        return Call('AdminUtils', 'sudo_set_subnet_emission_weights_v2', {'netuid': netuid, 'split': split})

    @staticmethod
    def sudo_set_subnet_gamma_emission_whitelisted(netuid: 'NetUid', whitelisted: 'bool') -> Call:
        "Whitelists a subnet for gamma emission, so subnets may give it gamma shares, or removes it, which moves every share of it to its subnet's miner slot. Root-only."
        return Call('AdminUtils', 'sudo_set_subnet_gamma_emission_whitelisted', {'netuid': netuid, 'whitelisted': whitelisted})

    @staticmethod
    def sudo_set_subnet_gamma_enabled(netuid: 'NetUid', enabled: 'bool') -> Call:
        'Enables or disables gamma minting on a subnet. Callable by the subnet owner or root; the root subnet is refused.'
        return Call('AdminUtils', 'sudo_set_subnet_gamma_enabled', {'netuid': netuid, 'enabled': enabled})

    @staticmethod
    def sudo_set_subnet_limit(max_subnets: 'u16') -> Call:
        'The extrinsic sets the subnet limit for the network. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the subnet limit.'
        return Call('AdminUtils', 'sudo_set_subnet_limit', {'max_subnets': max_subnets})

    @staticmethod
    def sudo_set_subnet_moving_alpha(alpha: 'FixedI128') -> Call:
        '# Arguments * `origin`: The origin of the call, which must be the root account. * `alpha`: The new moving alpha value for the SubnetMovingAlpha.  # Errors * `BadOrigin`: If the caller is not the root account.  # Weight Weight is handled by the `#[pallet::weight]` attribute.'
        return Call('AdminUtils', 'sudo_set_subnet_moving_alpha', {'alpha': alpha})

    @staticmethod
    def sudo_set_subnet_owner_cut(subnet_owner_cut: 'u16') -> Call:
        'Deprecated. The global owner cut was replaced by the per-subnet emission weight vector; set slot 2 (owner) through [`Call::sudo_set_subnet_emission_weights`]. Always returns `Error::Deprecated`.'
        return Call('AdminUtils', 'sudo_set_subnet_owner_cut', {'subnet_owner_cut': subnet_owner_cut})

    @staticmethod
    def sudo_set_subtoken_enabled(netuid: 'NetUid', subtoken_enabled: 'bool') -> Call:
        'Enables or disables subtoken trading for a given subnet.  # Arguments * `origin`: The origin of the call, which must be the root account. * `netuid`: The unique identifier of the subnet. * `subtoken_enabled`: A boolean indicating whether subtoken trading should be enabled or disabled.  # Errors * `BadOrigin`: If the caller is not the root account.  # Weight Weight is handled by the `#[pallet::weight]` attribute.'
        return Call('AdminUtils', 'sudo_set_subtoken_enabled', {'netuid': netuid, 'subtoken_enabled': subtoken_enabled})

    @staticmethod
    def sudo_set_tao_flow_cutoff(flow_cutoff: 'FixedI128') -> Call:
        'Sets TAO flow cutoff value (A)'
        return Call('AdminUtils', 'sudo_set_tao_flow_cutoff', {'flow_cutoff': flow_cutoff})

    @staticmethod
    def sudo_set_tao_flow_normalization_exponent(exponent: 'FixedU128') -> Call:
        'Sets TAO flow normalization exponent (p)'
        return Call('AdminUtils', 'sudo_set_tao_flow_normalization_exponent', {'exponent': exponent})

    @staticmethod
    def sudo_set_tao_flow_smoothing_factor(smoothing_factor: 'u64') -> Call:
        'Sets TAO flow smoothing factor (alpha)'
        return Call('AdminUtils', 'sudo_set_tao_flow_smoothing_factor', {'smoothing_factor': smoothing_factor})

    @staticmethod
    def sudo_set_tao_removal_mode(mode: 'TaoRemovalMode') -> Call:
        'Sets the global TAO removal mode for every recycle_or_burn site (fees, dust, swaps, lending custody, pool-tax TAO, root registration, leftover emission). - `Burn` (default): Balances issuance falls; Subtensor `TotalIssuance` does not. - `Recycle`: both fall (legacy re-mintable behaviour). Root only.'
        return Call('AdminUtils', 'sudo_set_tao_removal_mode', {'mode': mode})

    @staticmethod
    def sudo_set_tao_usd_price_oracle(oracle: 'Any') -> Call:
        'Sets the account that feeds the TAO/USD price; `None` removes it. The stored price is cleared, so the next feed is accepted as it is. Root-only.'
        return Call('AdminUtils', 'sudo_set_tao_usd_price_oracle', {'oracle': oracle})

    @staticmethod
    def sudo_set_target_registrations_per_interval(netuid: 'NetUid', target_registrations_per_interval: 'u16') -> Call:
        'The extrinsic sets the target registrations per interval for a subnet. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the target registrations per interval.'
        return Call('AdminUtils', 'sudo_set_target_registrations_per_interval', {'netuid': netuid, 'target_registrations_per_interval': target_registrations_per_interval})

    @staticmethod
    def sudo_set_tempo(netuid: 'NetUid', tempo: 'u16') -> Call:
        'The extrinsic sets the tempo for a subnet. It is callable by the subnet owner (bounded to `[MinTempo, MaxTempo]` and rate-limited to one change per `MinTempo` blocks) or the root account (any u16, no rate limit). Both respect the admin freeze window. A successful change resets the epoch cycle (`LastEpochBlock = current_block`).'
        return Call('AdminUtils', 'sudo_set_tempo', {'netuid': netuid, 'tempo': tempo})

    @staticmethod
    def sudo_set_toggle_transfer(netuid: 'NetUid', toggle: 'bool') -> Call:
        'Enable or disable atomic alpha transfers for a given subnet.  # Arguments * `origin`: The origin of the call, which must be the root account or subnet owner. * `netuid`: The unique identifier for the subnet. * `enabled`: A boolean flag to enable or disable Liquid Alpha.  # Weight This function has a fixed weight of 0 and is classified as an operational transaction that does not incur any fees.'
        return Call('AdminUtils', 'sudo_set_toggle_transfer', {'netuid': netuid, 'toggle': toggle})

    @staticmethod
    def sudo_set_total_issuance(total_issuance: 'TaoBalance') -> Call:
        'Deprecated. This extrinsic is no longer supported and always returns `Error::Deprecated`.'
        return Call('AdminUtils', 'sudo_set_total_issuance', {'total_issuance': total_issuance})

    @staticmethod
    def sudo_set_tx_delegate_take_rate_limit(tx_rate_limit: 'u64') -> Call:
        'The extrinsic sets the rate limit for delegate take transactions. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the rate limit for delegate take transactions.'
        return Call('AdminUtils', 'sudo_set_tx_delegate_take_rate_limit', {'tx_rate_limit': tx_rate_limit})

    @staticmethod
    def sudo_set_tx_rate_limit(tx_rate_limit: 'u64') -> Call:
        'The extrinsic sets the transaction rate limit for the network. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the transaction rate limit.'
        return Call('AdminUtils', 'sudo_set_tx_rate_limit', {'tx_rate_limit': tx_rate_limit})

    @staticmethod
    def sudo_set_weight_fee(parts: 'u32') -> Call:
        'Set native weight fee in Perbill parts. Zero disables this component.'
        return Call('AdminUtils', 'sudo_set_weight_fee', {'parts': parts})

    @staticmethod
    def sudo_set_weights_set_rate_limit(netuid: 'NetUid', weights_set_rate_limit: 'u64') -> Call:
        'The extrinsic sets the weights set rate limit for a subnet. It is only callable by the root account. The extrinsic will call the Subtensor pallet to set the weights set rate limit.'
        return Call('AdminUtils', 'sudo_set_weights_set_rate_limit', {'netuid': netuid, 'weights_set_rate_limit': weights_set_rate_limit})

    @staticmethod
    def sudo_set_weights_version_key(netuid: 'NetUid', weights_version_key: 'u64') -> Call:
        'The extrinsic sets the weights version key for a subnet. It is only callable by the root account or subnet owner. The extrinsic will call the Subtensor pallet to set the weights version key.'
        return Call('AdminUtils', 'sudo_set_weights_version_key', {'netuid': netuid, 'weights_version_key': weights_version_key})

    @staticmethod
    def sudo_set_yuma3_enabled(netuid: 'NetUid', enabled: 'bool') -> Call:
        'Enables or disables Yuma3 for a given subnet.  # Arguments * `origin`: The origin of the call, which must be the root account or subnet owner. * `netuid`: The unique identifier for the subnet. * `enabled`: A boolean flag to enable or disable Yuma3.  # Weight This function has a fixed weight of 0 and is classified as an operational transaction that does not incur any fees.'
        return Call('AdminUtils', 'sudo_set_yuma3_enabled', {'netuid': netuid, 'enabled': enabled})

    @staticmethod
    def sudo_toggle_evm_precompile(precompile_id: 'PrecompileEnum', enabled: 'bool') -> Call:
        'Toggles the enablement of an EVM precompile.  # Arguments * `origin`: The origin of the call, which must be the root account. * `precompile_id`: The identifier of the EVM precompile to toggle. * `enabled`: The new enablement state of the precompile.  # Errors * `BadOrigin`: If the caller is not the root account.  # Weight Weight is handled by the `#[pallet::weight]` attribute.'
        return Call('AdminUtils', 'sudo_toggle_evm_precompile', {'precompile_id': precompile_id, 'enabled': enabled})

    @staticmethod
    def sudo_trim_null_uids_batch(netuid: 'NetUid', target: 'u16') -> Call:
        'Continue explicit Null pruning by at most 64 UID deletions. Every batch leaves the subnet usable. Only the same final target may continue the original operation without restarting its cooldown.'
        return Call('AdminUtils', 'sudo_trim_null_uids_batch', {'netuid': netuid, 'target': target})

    @staticmethod
    def sudo_trim_to_max_allowed_uids(netuid: 'NetUid', max_n: 'u16') -> Call:
        'Trims the maximum number of UIDs for a subnet.  The trimming is done by sorting the UIDs by emission descending and then trimming the lowest emitters while preserving temporally and owner immune UIDs. The UIDs are then compressed to the left and storage is migrated to the new compressed UIDs.'
        return Call('AdminUtils', 'sudo_trim_to_max_allowed_uids', {'netuid': netuid, 'max_n': max_n})

    @staticmethod
    def swap_authorities(new_authorities: 'BoundedVec') -> Call:
        'The extrinsic sets the new authorities for Aura consensus. It is only callable by the root account. The extrinsic will call the Aura pallet to change the authorities.'
        return Call('AdminUtils', 'swap_authorities', {'new_authorities': new_authorities})

    @staticmethod
    def swap_legacy_authorities(new_authorities: 'BoundedVec') -> Call:
        'Execute an Aura rotation encoded before tagged consensus keys were introduced.'
        return Call('AdminUtils', 'swap_legacy_authorities', {'new_authorities': new_authorities})


class SafeMode:
    """Call builders for the SafeMode pallet."""

    @staticmethod
    def enter() -> Call:
        "Enter safe-mode permissionlessly for [`Config::EnterDuration`] blocks.  Reserves [`Config::EnterDepositAmount`] from the caller's account. Emits an [`Event::Entered`] event on success. Errors with [`Error::Entered`] if the safe-mode is already entered. Errors with [`Error::NotConfigured`] if the deposit amount is `None`."
        return Call('SafeMode', 'enter', {})

    @staticmethod
    def extend() -> Call:
        "Extend the safe-mode permissionlessly for [`Config::ExtendDuration`] blocks.  This accumulates on top of the current remaining duration. Reserves [`Config::ExtendDepositAmount`] from the caller's account. Emits an [`Event::Extended`] event on success. Errors with [`Error::Exited`] if the safe-mode is entered. Errors with [`Error::NotConfigured`] if the deposit amount is `None`.  This may be called by any signed origin with [`Config::ExtendDepositAmount`] free currency to reserve. This call can be disabled for all origins by configuring [`Config::ExtendDepositAmount`] to `None`."
        return Call('SafeMode', 'extend', {})

    @staticmethod
    def force_enter() -> Call:
        'Enter safe-mode by force for a per-origin configured number of blocks.  Emits an [`Event::Entered`] event on success. Errors with [`Error::Entered`] if the safe-mode is already entered.  Can only be called by the [`Config::ForceEnterOrigin`] origin.'
        return Call('SafeMode', 'force_enter', {})

    @staticmethod
    def force_exit() -> Call:
        'Exit safe-mode by force.  Emits an [`Event::Exited`] with [`ExitReason::Force`] event on success. Errors with [`Error::Exited`] if the safe-mode is inactive.  Note: `safe-mode` will be automatically deactivated by [`Pallet::on_initialize`] hook after the block height is greater than the [`EnteredUntil`] storage item. Emits an [`Event::Exited`] with [`ExitReason::Timeout`] event when deactivated in the hook.'
        return Call('SafeMode', 'force_exit', {})

    @staticmethod
    def force_extend() -> Call:
        'Extend the safe-mode by force for a per-origin configured number of blocks.  Emits an [`Event::Extended`] event on success. Errors with [`Error::Exited`] if the safe-mode is inactive.  Can only be called by the [`Config::ForceExtendOrigin`] origin.'
        return Call('SafeMode', 'force_extend', {})

    @staticmethod
    def force_release_deposit(account: 'AccountId32', block: 'u32') -> Call:
        'Force to release a deposit for an account that entered safe-mode at a given historical block.  This can be called while safe-mode is still entered.  Emits a [`Event::DepositReleased`] event on success. Errors with [`Error::Entered`] if safe-mode is entered. Errors with [`Error::NoDeposit`] if the payee has no reserved currency at the specified block.  Can only be called by the [`Config::ForceDepositOrigin`] origin.'
        return Call('SafeMode', 'force_release_deposit', {'account': account, 'block': block})

    @staticmethod
    def force_slash_deposit(account: 'AccountId32', block: 'u32') -> Call:
        'Slash a deposit for an account that entered or extended safe-mode at a given historical block.  This can only be called while safe-mode is entered.  Emits a [`Event::DepositSlashed`] event on success. Errors with [`Error::Entered`] if safe-mode is entered.  Can only be called by the [`Config::ForceDepositOrigin`] origin.'
        return Call('SafeMode', 'force_slash_deposit', {'account': account, 'block': block})

    @staticmethod
    def release_deposit(account: 'AccountId32', block: 'u32') -> Call:
        'Permissionlessly release a deposit for an account that entered safe-mode at a given historical block.  The call can be completely disabled by setting [`Config::ReleaseDelay`] to `None`. This cannot be called while safe-mode is entered and not until [`Config::ReleaseDelay`] blocks have passed since safe-mode was entered.  Emits a [`Event::DepositReleased`] event on success. Errors with [`Error::Entered`] if the safe-mode is entered. Errors with [`Error::CannotReleaseYet`] if [`Config::ReleaseDelay`] block have not passed since safe-mode was entered. Errors with [`Error::NoDeposit`] if the payee has no reserved currency at the block specified.'
        return Call('SafeMode', 'release_deposit', {'account': account, 'block': block})


class Ethereum:
    """Call builders for the Ethereum pallet."""

    @staticmethod
    def transact(transaction: 'TransactionV3') -> Call:
        'Transact an Ethereum transaction.'
        return Call('Ethereum', 'transact', {'transaction': transaction})


class EVM:
    """Call builders for the EVM pallet."""

    @staticmethod
    def call(source: 'H160', target: 'H160', input: 'Any', value: 'U256', gas_limit: 'u64', max_fee_per_gas: 'U256', max_priority_fee_per_gas: 'Any', nonce: 'Any', access_list: 'Any', authorization_list: 'Any') -> Call:
        'Issue an EVM call operation. This is similar to a message call transaction in Ethereum. The native origin lookup precedes gas admission, so charge it independently of gas on call/create/create2, including every error and weight refund.'
        return Call('EVM', 'call', {'source': source, 'target': target, 'input': input, 'value': value, 'gas_limit': gas_limit, 'max_fee_per_gas': max_fee_per_gas, 'max_priority_fee_per_gas': max_priority_fee_per_gas, 'nonce': nonce, 'access_list': access_list, 'authorization_list': authorization_list})

    @staticmethod
    def create(source: 'H160', init: 'Any', value: 'U256', gas_limit: 'u64', max_fee_per_gas: 'U256', max_priority_fee_per_gas: 'Any', nonce: 'Any', access_list: 'Any', authorization_list: 'Any') -> Call:
        'Issue an EVM create operation. This is similar to a contract creation transaction in Ethereum.'
        return Call('EVM', 'create', {'source': source, 'init': init, 'value': value, 'gas_limit': gas_limit, 'max_fee_per_gas': max_fee_per_gas, 'max_priority_fee_per_gas': max_priority_fee_per_gas, 'nonce': nonce, 'access_list': access_list, 'authorization_list': authorization_list})

    @staticmethod
    def create2(source: 'H160', init: 'Any', salt: 'H256', value: 'U256', gas_limit: 'u64', max_fee_per_gas: 'U256', max_priority_fee_per_gas: 'Any', nonce: 'Any', access_list: 'Any', authorization_list: 'Any') -> Call:
        'Issue an EVM create2 operation.'
        return Call('EVM', 'create2', {'source': source, 'init': init, 'salt': salt, 'value': value, 'gas_limit': gas_limit, 'max_fee_per_gas': max_fee_per_gas, 'max_priority_fee_per_gas': max_priority_fee_per_gas, 'nonce': nonce, 'access_list': access_list, 'authorization_list': authorization_list})

    @staticmethod
    def deposit(address: 'H160', value: 'Any') -> Call:
        'Transfer native currency to an EVM address using its mapping at execution. A missing value transfers all spendable currency while keeping the account alive. Resolving the address here avoids funding an obsolete backing account if a protected alias is established after transaction construction.'
        return Call('EVM', 'deposit', {'address': address, 'value': value})

    @staticmethod
    def disable_whitelist(disabled: 'bool') -> Call:
        return Call('EVM', 'disable_whitelist', {'disabled': disabled})

    @staticmethod
    def set_whitelist(new: 'Any') -> Call:
        return Call('EVM', 'set_whitelist', {'new': new})

    @staticmethod
    def withdraw(address: 'H160', value: 'TaoBalance') -> Call:
        'Withdraw balance from EVM into currency/balances pallet.'
        return Call('EVM', 'withdraw', {'address': address, 'value': value})


class BaseFee:
    """Call builders for the BaseFee pallet."""

    @staticmethod
    def set_base_fee_per_gas(fee: 'U256') -> Call:
        return Call('BaseFee', 'set_base_fee_per_gas', {'fee': fee})

    @staticmethod
    def set_elasticity(elasticity: 'Permill') -> Call:
        return Call('BaseFee', 'set_elasticity', {'elasticity': elasticity})


class Drand:
    """Call builders for the Drand pallet."""

    @staticmethod
    def set_beacon_config(config_payload: 'BeaconConfigurationPayload', signature: 'Any') -> Call:
        'allows the root user to set the beacon configuration generally this would be called from an offchain worker context. there is no verification of configurations, so be careful with this.  * `origin`: the root user * `config`: the beacon configuration'
        return Call('Drand', 'set_beacon_config', {'config_payload': config_payload, 'signature': signature})

    @staticmethod
    def set_oldest_stored_round(oldest_round: 'u64') -> Call:
        'allows the root user to set the oldest stored round'
        return Call('Drand', 'set_oldest_stored_round', {'oldest_round': oldest_round})

    @staticmethod
    def write_pulse(pulses_payload: 'PulsesPayload', signature: 'Any') -> Call:
        'Verify and write a pulse from the beacon into the runtime'
        return Call('Drand', 'write_pulse', {'pulses_payload': pulses_payload, 'signature': signature})


class Crowdloan:
    """Call builders for the Crowdloan pallet."""

    @staticmethod
    def contribute(crowdloan_id: 'Any', amount: 'Any') -> Call:
        'Contribute to an active crowdloan.  The contribution will be transferred to the crowdloan account and will be refunded if the crowdloan fails to raise the cap. If the contribution would raise the amount above the cap, the contribution will be set to the amount that is left to be raised.  The dispatch origin for this call must be _Signed_.  Parameters: - `crowdloan_id`: The id of the crowdloan to contribute to. - `amount`: The amount to contribute.'
        return Call('Crowdloan', 'contribute', {'crowdloan_id': crowdloan_id, 'amount': amount})

    @staticmethod
    def create(deposit: 'Any', min_contribution: 'Any', cap: 'Any', end: 'Any', call: 'Any', target_address: 'Any') -> Call:
        'Create a crowdloan that will raise funds up to a maximum cap and if successful, will either transfer funds to the target address or dispatch the call (using creator origin). Exactly one of call or target address must be provided. Providing both, or providing neither, is rejected.  The initial deposit will be transferred to the crowdloan account and will be refunded in case the crowdloan fails to raise the cap. Additionally, the creator will pay for the execution of the call.  The dispatch origin for this call must be _Signed_.  Parameters: - `deposit`: The initial deposit from the creator. - `min_contribution`: The minimum contribution required to contribute to the crowdloan. - `cap`: The maximum amount of funds that can be raised. - `end`: The block number at which the crowdloan will end. - `call`: The call to dispatch when the crowdloan is finalized. - `target_address`: The address to transfer the raised funds to.'
        return Call('Crowdloan', 'create', {'deposit': deposit, 'min_contribution': min_contribution, 'cap': cap, 'end': end, 'call': call, 'target_address': target_address})

    @staticmethod
    def dissolve(crowdloan_id: 'Any') -> Call:
        "Dissolve a crowdloan.  The crowdloan will be removed from the storage. All contributions must have been refunded before the crowdloan can be dissolved (except the creator's one).  The dispatch origin for this call must be _Signed_ and must be the creator of the crowdloan.  Parameters: - `crowdloan_id`: The id of the crowdloan to dissolve."
        return Call('Crowdloan', 'dissolve', {'crowdloan_id': crowdloan_id})

    @staticmethod
    def finalize(crowdloan_id: 'Any') -> Call:
        'Finalize crowdloan that has reached the cap.  The call will either transfer the raised amount to the configured target address or dispatch the configured call using the creator origin. The stored crowdloan must contain exactly one of target address or call; if both or neither are set, finalization fails before transfer or dispatch.  When dispatching a call, the CurrentCrowdloanId will be set to the crowdloan id being finalized so the dispatched call can access it temporarily by accessing the `CurrentCrowdloanId` storage item. The call must spend the full raised amount from the funds account; otherwise finalization and any partial effects are rolled back.  The dispatch origin for this call must be _Signed_ and must be the creator of the crowdloan.  Parameters: - `crowdloan_id`: The id of the crowdloan to finalize.'
        return Call('Crowdloan', 'finalize', {'crowdloan_id': crowdloan_id})

    @staticmethod
    def refund(crowdloan_id: 'Any') -> Call:
        "Refund contributors of a non-finalized crowdloan.  The call will try to refund all contributors (excluding the creator) up to the limit defined by the `RefundContributorsLimit`. If the limit is reached, the call will stop and the crowdloan will be marked as partially refunded. It may be needed to dispatch this call multiple times to refund all contributors.  The dispatch origin for this call must be _Signed_ and doesn't need to be the creator of the crowdloan.  Parameters: - `crowdloan_id`: The id of the crowdloan to refund."
        return Call('Crowdloan', 'refund', {'crowdloan_id': crowdloan_id})

    @staticmethod
    def set_max_contribution(crowdloan_id: 'Any', new_max_contribution: 'Any') -> Call:
        'Set or clear the maximum cumulative contribution allowed per contributor for a non-finalized crowdloan.  The dispatch origin for this call must be _Signed_ and must be the creator of the crowdloan.  Parameters: - `crowdloan_id`: The id of the crowdloan to update the maximum contribution of. - `new_max_contribution`: The new optional maximum contribution.'
        return Call('Crowdloan', 'set_max_contribution', {'crowdloan_id': crowdloan_id, 'new_max_contribution': new_max_contribution})

    @staticmethod
    def update_cap(crowdloan_id: 'Any', new_cap: 'Any') -> Call:
        'Update the cap of a non-finalized crowdloan.  The dispatch origin for this call must be _Signed_ and must be the creator of the crowdloan.  Parameters: - `crowdloan_id`: The id of the crowdloan to update the cap of. - `new_cap`: The new cap.'
        return Call('Crowdloan', 'update_cap', {'crowdloan_id': crowdloan_id, 'new_cap': new_cap})

    @staticmethod
    def update_end(crowdloan_id: 'Any', new_end: 'Any') -> Call:
        'Update the end block of a non-finalized crowdloan.  The dispatch origin for this call must be _Signed_ and must be the creator of the crowdloan.  Parameters: - `crowdloan_id`: The id of the crowdloan to update the end block of. - `new_end`: The new end block.'
        return Call('Crowdloan', 'update_end', {'crowdloan_id': crowdloan_id, 'new_end': new_end})

    @staticmethod
    def update_min_contribution(crowdloan_id: 'Any', new_min_contribution: 'Any') -> Call:
        'Update the minimum contribution of a non-finalized crowdloan.  If a maximum contribution is configured, the new minimum contribution must not exceed it.  The dispatch origin for this call must be _Signed_ and must be the creator of the crowdloan.  Parameters: - `crowdloan_id`: The id of the crowdloan to update the minimum contribution of. - `new_min_contribution`: The new minimum contribution.'
        return Call('Crowdloan', 'update_min_contribution', {'crowdloan_id': crowdloan_id, 'new_min_contribution': new_min_contribution})

    @staticmethod
    def withdraw(crowdloan_id: 'Any') -> Call:
        'Withdraw a contribution from an active (not yet finalized or dissolved) crowdloan.  Only contributions over the deposit can be withdrawn by the creator.  The dispatch origin for this call must be _Signed_.  Parameters: - `crowdloan_id`: The id of the crowdloan to withdraw from.'
        return Call('Crowdloan', 'withdraw', {'crowdloan_id': crowdloan_id})


class Swap:
    """Call builders for the Swap pallet."""

    @staticmethod
    def add_liquidity(hotkey: 'AccountId32', netuid: 'NetUid', tick_low: 'TickIndex', tick_high: 'TickIndex', liquidity: 'u64') -> Call:
        'DEPRECATED'
        return Call('Swap', 'add_liquidity', {'hotkey': hotkey, 'netuid': netuid, 'tick_low': tick_low, 'tick_high': tick_high, 'liquidity': liquidity})

    @staticmethod
    def clear_fee_rate(netuid: 'NetUid') -> Call:
        "Remove a subnet's explicit fee, returning it to the global fallback."
        return Call('Swap', 'clear_fee_rate', {'netuid': netuid})

    @staticmethod
    def disable_lp() -> Call:
        'DEPRECATED'
        return Call('Swap', 'disable_lp', {})

    @staticmethod
    def modify_position(hotkey: 'AccountId32', netuid: 'NetUid', position_id: 'PositionId', liquidity_delta: 'i64') -> Call:
        'DEPRECATED'
        return Call('Swap', 'modify_position', {'hotkey': hotkey, 'netuid': netuid, 'position_id': position_id, 'liquidity_delta': liquidity_delta})

    @staticmethod
    def remove_liquidity(hotkey: 'AccountId32', netuid: 'NetUid', position_id: 'PositionId') -> Call:
        'DEPRECATED'
        return Call('Swap', 'remove_liquidity', {'hotkey': hotkey, 'netuid': netuid, 'position_id': position_id})

    @staticmethod
    def set_default_fee_rate(rate: 'u16') -> Call:
        'Set the global fallback swap fee. Subnets with an explicit `FeeRate` keep it.'
        return Call('Swap', 'set_default_fee_rate', {'rate': rate})

    @staticmethod
    def set_fee_rate(netuid: 'NetUid', rate: 'u16') -> Call:
        'Set the fee rate for swaps on a specific subnet (normalized value). For example, 0.3% is approximately 196.  Only callable by the admin origin'
        return Call('Swap', 'set_fee_rate', {'netuid': netuid, 'rate': rate})

    @staticmethod
    def toggle_user_liquidity(netuid: 'NetUid', enable: 'bool') -> Call:
        'DEPRECATED'
        return Call('Swap', 'toggle_user_liquidity', {'netuid': netuid, 'enable': enable})


class Contracts:
    """Call builders for the Contracts pallet."""

    @staticmethod
    def call(dest: 'MultiAddress', value: 'Any', gas_limit: 'Weight', storage_deposit_limit: 'Any', data: 'Any') -> Call:
        'Makes a call to an account, optionally transferring some balance.  # Parameters  * `dest`: Address of the contract to call. * `value`: The balance to transfer from the `origin` to `dest`. * `gas_limit`: The gas limit enforced when executing the constructor. * `storage_deposit_limit`: The maximum amount of balance that can be charged from the caller to pay for the storage consumed. * `data`: The input data to pass to the contract.  * If the account is a smart-contract account, the associated code will be executed and any value will be transferred. * If the account is a regular account, any value will be transferred. * If no account exists and the call value is not less than `existential_deposit`, a regular account will be created and any value will be transferred.'
        return Call('Contracts', 'call', {'dest': dest, 'value': value, 'gas_limit': gas_limit, 'storage_deposit_limit': storage_deposit_limit, 'data': data})

    @staticmethod
    def call_old_weight(dest: 'MultiAddress', value: 'Any', gas_limit: 'Any', storage_deposit_limit: 'Any', data: 'Any') -> Call:
        'Deprecated version if [`Self::call`] for use in an in-storage `Call`.'
        return Call('Contracts', 'call_old_weight', {'dest': dest, 'value': value, 'gas_limit': gas_limit, 'storage_deposit_limit': storage_deposit_limit, 'data': data})

    @staticmethod
    def instantiate(value: 'Any', gas_limit: 'Weight', storage_deposit_limit: 'Any', code_hash: 'H256', data: 'Any', salt: 'Any') -> Call:
        'Instantiates a contract from a previously deployed wasm binary.  This function is identical to [`Self::instantiate_with_code`] but without the code deployment step. Instead, the `code_hash` of an on-chain deployed wasm binary must be supplied.'
        return Call('Contracts', 'instantiate', {'value': value, 'gas_limit': gas_limit, 'storage_deposit_limit': storage_deposit_limit, 'code_hash': code_hash, 'data': data, 'salt': salt})

    @staticmethod
    def instantiate_old_weight(value: 'Any', gas_limit: 'Any', storage_deposit_limit: 'Any', code_hash: 'H256', data: 'Any', salt: 'Any') -> Call:
        'Deprecated version if [`Self::instantiate`] for use in an in-storage `Call`.'
        return Call('Contracts', 'instantiate_old_weight', {'value': value, 'gas_limit': gas_limit, 'storage_deposit_limit': storage_deposit_limit, 'code_hash': code_hash, 'data': data, 'salt': salt})

    @staticmethod
    def instantiate_with_code(value: 'Any', gas_limit: 'Weight', storage_deposit_limit: 'Any', code: 'Any', data: 'Any', salt: 'Any') -> Call:
        'Instantiates a new contract from the supplied `code` optionally transferring some balance.  This dispatchable has the same effect as calling [`Self::upload_code`] + [`Self::instantiate`]. Bundling them together provides efficiency gains. Please also check the documentation of [`Self::upload_code`].  # Parameters  * `value`: The balance to transfer from the `origin` to the newly created contract. * `gas_limit`: The gas limit enforced when executing the constructor. * `storage_deposit_limit`: The maximum amount of balance that can be charged/reserved from the caller to pay for the storage consumed. * `code`: The contract code to deploy in raw bytes. * `data`: The input data to pass to the contract constructor. * `salt`: Used for the address derivation. See [`Pallet::contract_address`].  Instantiation is executed as follows:  - The supplied `code` is deployed, and a `code_hash` is created for that code. - If the `code_hash` already exists on the chain the underlying `code` will be shared. - The destination address is computed based on the sender, code_hash and the salt. - The smart-contract account is created at the computed address. - The `value` is transferred to the new account. - The `deploy` function is executed in the context of the newly-created account.'
        return Call('Contracts', 'instantiate_with_code', {'value': value, 'gas_limit': gas_limit, 'storage_deposit_limit': storage_deposit_limit, 'code': code, 'data': data, 'salt': salt})

    @staticmethod
    def instantiate_with_code_old_weight(value: 'Any', gas_limit: 'Any', storage_deposit_limit: 'Any', code: 'Any', data: 'Any', salt: 'Any') -> Call:
        'Deprecated version if [`Self::instantiate_with_code`] for use in an in-storage `Call`.'
        return Call('Contracts', 'instantiate_with_code_old_weight', {'value': value, 'gas_limit': gas_limit, 'storage_deposit_limit': storage_deposit_limit, 'code': code, 'data': data, 'salt': salt})

    @staticmethod
    def migrate(weight_limit: 'Weight') -> Call:
        "When a migration is in progress, this dispatchable can be used to run migration steps. Calls that contribute to advancing the migration have their fees waived, as it's helpful for the chain. Note that while the migration is in progress, the pallet will also leverage the `on_idle` hooks to run migration steps."
        return Call('Contracts', 'migrate', {'weight_limit': weight_limit})

    @staticmethod
    def remove_code(code_hash: 'H256') -> Call:
        'Remove the code stored under `code_hash` and refund the deposit to its owner.  A code can only be removed by its original uploader (its owner) and only if it is not used by any contract.'
        return Call('Contracts', 'remove_code', {'code_hash': code_hash})

    @staticmethod
    def set_code(dest: 'MultiAddress', code_hash: 'H256') -> Call:
        'Privileged function that changes the code of an existing contract.  This takes care of updating refcounts and all other necessary operations. Returns an error if either the `code_hash` or `dest` do not exist.  # Note  This does **not** change the address of the contract in question. This means that the contract address is no longer derived from its code hash after calling this dispatchable.'
        return Call('Contracts', 'set_code', {'dest': dest, 'code_hash': code_hash})

    @staticmethod
    def upload_code(code: 'Any', storage_deposit_limit: 'Any', determinism: 'Determinism') -> Call:
        'Upload new `code` without instantiating a contract from it.  If the code does not already exist a deposit is reserved from the caller and unreserved only when [`Self::remove_code`] is called. The size of the reserve depends on the size of the supplied `code`.  If the code already exists in storage it will still return `Ok` and upgrades the in storage version to the current [`InstructionWeights::version`](InstructionWeights).  - `determinism`: If this is set to any other value but [`Determinism::Enforced`] then the only way to use this code is to delegate call into it from an offchain execution. Set to [`Determinism::Enforced`] if in doubt.  # Note  Anyone can instantiate a contract from any uploaded code and thus prevent its removal. To avoid this situation a constructor could employ access control so that it can only be instantiated by permissioned entities. The same is true when uploading through [`Self::instantiate_with_code`].  Use [`Determinism::Relaxed`] exclusively for non-deterministic code. If the uploaded code is deterministic, specifying [`Determinism::Relaxed`] will be disregarded and result in higher gas costs.'
        return Call('Contracts', 'upload_code', {'code': code, 'storage_deposit_limit': storage_deposit_limit, 'determinism': determinism})


class MevShield:
    """Call builders for the MevShield pallet."""

    @staticmethod
    def announce_next_key(enc_key: 'Any') -> Call:
        "Rotate the key chain and announce the current author's ML-KEM encapsulation key.  Called as an inherent every block. `enc_key` is `None` on node failure, which removes the author from future shielded tx eligibility.  Key rotation order (using pre-update AuthorKeys): 1. CurrentKey  ← PendingKey 2. PendingKey  ← NextKey 3. NextKey     ← next-next author's key  (user-facing) 4. AuthorKeys[current] ← announced key"
        return Call('MevShield', 'announce_next_key', {'enc_key': enc_key})

    @staticmethod
    def set_max_extrinsic_weight(value: 'u64') -> Call:
        'Set the maximum weight allowed for a single extrinsic during on_initialize processing. Extrinsics exceeding this limit are removed from the queue. Rejects values exceeding the absolute limit.'
        return Call('MevShield', 'set_max_extrinsic_weight', {'value': value})

    @staticmethod
    def set_max_pending_extrinsics_number(value: 'u32') -> Call:
        'Set the maximum number of pending extrinsics allowed in the queue.'
        return Call('MevShield', 'set_max_pending_extrinsics_number', {'value': value})

    @staticmethod
    def set_on_initialize_weight(value: 'u64') -> Call:
        'Set the maximum weight allowed for on_initialize processing. Rejects values exceeding the absolute limit (half of total block weight).'
        return Call('MevShield', 'set_on_initialize_weight', {'value': value})

    @staticmethod
    def set_stored_extrinsic_lifetime(value: 'u32') -> Call:
        'Set the extrinsic lifetime (max blocks between submission and execution).'
        return Call('MevShield', 'set_stored_extrinsic_lifetime', {'value': value})

    @staticmethod
    def store_encrypted(encrypted_call: 'BoundedVec') -> Call:
        'Store an encrypted extrinsic for later execution in on_initialize.'
        return Call('MevShield', 'store_encrypted', {'encrypted_call': encrypted_call})

    @staticmethod
    def submit_encrypted(ciphertext: 'BoundedVec') -> Call:
        'Users submit an encrypted wrapper.  Client‑side:  1. Read `NextKey` (ML‑KEM encapsulation key bytes) from storage. 2. Sign your extrinsic so that it can be executed when added to the pool, i.e. you may need to increment the nonce if you submit using the same account. 3. Encrypt:  plaintext = signed_extrinsic key_hash = xxhash128(NextKey) kem_len = Length of kem_ct in bytes (u16) kem_ct = Ciphertext from ML‑KEM‑768 nonce = Random 24 bytes used for XChaCha20‑Poly1305 aead_ct = Ciphertext from XChaCha20‑Poly1305  with ML‑KEM‑768 + XChaCha20‑Poly1305, producing  ciphertext = key_hash || kem_len || kem_ct || nonce || aead_ct'
        return Call('MevShield', 'submit_encrypted', {'ciphertext': ciphertext})


class LimitOrders:
    """Call builders for the LimitOrders pallet."""

    @staticmethod
    def authorize_order(order: 'VersionedOrder') -> Call:
        "Approve every economic term through the owner's normal origin. The owner must have a live System account and may hold eight live approvals. New nonces must increase. Terminal/expired slots are reclaimed here; account reaping removes all approvals without retaining any balance. The explicit Authorized order includes its replay-protection nonce."
        return Call('LimitOrders', 'authorize_order', {'order': order})

    @staticmethod
    def cancel_order(order: 'VersionedOrder') -> Call:
        "Register a cancellation intent for an order.  Must be called by the order's signer. The full `Order` payload is provided so the pallet can derive the `OrderId`. Once marked Cancelled, the order can never be executed."
        return Call('LimitOrders', 'cancel_order', {'order': order})

    @staticmethod
    def execute_batched_orders(netuid: 'NetUid', orders: 'BoundedVec') -> Call:
        "Execute a batch of signed limit orders for a single subnet using aggregated (netted) pool interaction.  Unlike `execute_orders`, which hits the pool once per order, this extrinsic:  1. Validates every order's authorization, expiry, status and price; any failure aborts the entire batch. 2. Fetches the current price once. 3. Aggregates all valid buy inputs (TAO) and sell inputs (alpha). 4. Nets the two sides: only the residual amount touches the pool in a single swap, minimising price impact. 5. Distributes outputs pro-rata: - Dominant-side orders split the pool output proportionally to their individual net amounts. - Offset-side orders are filled internally at the current price (no pool interaction for them). 6. Collects protocol fees (TAO for buy orders, alpha → TAO for sell orders) and routes them to `FeeCollector`.  All orders must target `netuid`; a mismatch aborts the batch. Classical and account-approved entries may be mixed, with at most eight entries using account approval."
        return Call('LimitOrders', 'execute_batched_orders', {'netuid': netuid, 'orders': orders})

    @staticmethod
    def execute_orders(orders: 'BoundedVec', should_fail: 'bool') -> Call:
        'Execute classical and account-approved orders in one batch. Each order independently authenticates its owner and permitted relayer; at most eight entries may use account approval.  The `should_fail` flag controls how individual order failures are handled:  - When `false` (best-effort): orders whose price condition is not yet met are silently skipped so that a single stale order cannot block the rest of the batch. Orders that fail for any other reason (expired, bad signature, etc.) are also skipped; the admin is expected to filter these off-chain. - When `true` (all-or-nothing): the first order failure aborts the whole batch by returning the underlying error, reverting any orders already executed in this call.'
        return Call('LimitOrders', 'execute_orders', {'orders': orders, 'should_fail': should_fail})

    @staticmethod
    def prune_linked_output(order_id: 'H256') -> Call:
        'Remove a provider record. The signer may prune at any time; anyone may prune after `expires_at`. Moves no funds.'
        return Call('LimitOrders', 'prune_linked_output', {'order_id': order_id})

    @staticmethod
    def set_pallet_status(enabled: 'bool') -> Call:
        'Set a status for the limit orders pallet  Must be called by root It allows disabling or enabling the pallet true means enabling, false means disabling'
        return Call('LimitOrders', 'set_pallet_status', {'enabled': enabled})


class HashedAccounts:
    """Call builders for the HashedAccounts pallet."""

    @staticmethod
    def check_derived(descriptor: 'DerivedDescriptor') -> Call:
        return Call('HashedAccounts', 'check_derived', {'descriptor': descriptor})

    @staticmethod
    def check_registered(descriptor: 'RegistrationDescriptor') -> Call:
        "Check a recipient's registration without reserving funds or creating an account. An atomic payment must fail if a reorg removed its setup."
        return Call('HashedAccounts', 'check_registered', {'descriptor': descriptor})

    @staticmethod
    def check_registration_deposit(max_deposit: 'TaoBalance') -> Call:
        'Reject an atomic registration batch if its approved reserve is stale. This read-only guard remains available while registration is disabled.'
        return Call('HashedAccounts', 'check_registration_deposit', {'max_deposit': max_deposit})

    @staticmethod
    def register(descriptor: 'RegistrationDescriptor') -> Call:
        'Bind an account to its hidden initial key for the selected scheme. Anyone may sponsor the permanent deposit without gaining authority. Idempotent registration never changes an existing authorization.'
        return Call('HashedAccounts', 'register', {'descriptor': descriptor})

    @staticmethod
    def register_derived(descriptor: 'DerivedDescriptor') -> Call:
        return Call('HashedAccounts', 'register_derived', {'descriptor': descriptor})

    @staticmethod
    def register_derived_sponsored(descriptor: 'DerivedDescriptor', deposit_payer: 'AccountId32') -> Call:
        "Register through the derived account's own authority while an explicitly consenting outer signer pays the permanent deposit."
        return Call('HashedAccounts', 'register_derived_sponsored', {'descriptor': descriptor, 'deposit_payer': deposit_payer})


class PqKeys:
    """Call builders for the PqKeys pallet."""

    @staticmethod
    def bind_h160_with_commitment(address: 'H160', commitment: 'KeyCommitment', eth_signature: 'Any') -> Call:
        return Call('PqKeys', 'bind_h160_with_commitment', {'address': address, 'commitment': commitment, 'eth_signature': eth_signature})

    @staticmethod
    def bind_h160_with_ec_signature(address: 'H160', scheme: 'PqScheme', pq_public: 'BoundedVec', eth_signature: 'Any', pq_signature: 'BoundedVec') -> Call:
        'Authorize an H160 using its Ethereum ECDSA key and the new ML-DSA key. Both signatures are checked in unsigned validation and again in dispatch.'
        return Call('PqKeys', 'bind_h160_with_ec_signature', {'address': address, 'scheme': scheme, 'pq_public': pq_public, 'eth_signature': eth_signature, 'pq_signature': pq_signature})

    @staticmethod
    def bind_sudo_pq_key(scheme: 'PqScheme', pq_public: 'BoundedVec', pq_signature: 'BoundedVec') -> Call:
        'Root-only binding of a PQ key (`MlDsa44`, `MlDsa65`, or `SlhDsaShake128s`) to the active `Sudo::Key` account, requiring a PQ possession signature.'
        return Call('PqKeys', 'bind_sudo_pq_key', {'scheme': scheme, 'pq_public': pq_public, 'pq_signature': pq_signature})

    @staticmethod
    def bind_with_commitment(commitment: 'KeyCommitment') -> Call:
        'Bind to an algorithm-tagged commitment before the EC freeze. The signed origin authorizes this account; no separate key-possession proof is required.'
        return Call('PqKeys', 'bind_with_commitment', {'commitment': commitment})

    @staticmethod
    def bind_with_ec_signature(scheme: 'PqScheme', pq_public: 'BoundedVec', pq_signature: 'BoundedVec') -> Call:
        'Pre-freeze opt-in PQ key binding for custody and derived keys; unavailable after a freeze.'
        return Call('PqKeys', 'bind_with_ec_signature', {'scheme': scheme, 'pq_public': pq_public, 'pq_signature': pq_signature})

    @staticmethod
    def evm_call(source: 'H160', target: 'H160', input: 'Any', value: 'U256', gas_limit: 'u64', max_fee_per_gas: 'U256', max_priority_fee_per_gas: 'Any', access_list: 'Any') -> Call:
        'Execute as the bound H160. The outer PQ signature, nonce and ordinary transaction fees are checked by Executive; EVM gas is charged by the runner.'
        return Call('PqKeys', 'evm_call', {'source': source, 'target': target, 'input': input, 'value': value, 'gas_limit': gas_limit, 'max_fee_per_gas': max_fee_per_gas, 'max_priority_fee_per_gas': max_priority_fee_per_gas, 'access_list': access_list})

    @staticmethod
    def evm_create(source: 'H160', init: 'Any', value: 'U256', gas_limit: 'u64', max_fee_per_gas: 'U256', max_priority_fee_per_gas: 'Any', access_list: 'Any') -> Call:
        'Deploy a contract via CREATE as the bound H160. The outer PQ signature, nonce and ordinary transaction fees are checked by Executive; EVM gas is charged by the runner.'
        return Call('PqKeys', 'evm_create', {'source': source, 'init': init, 'value': value, 'gas_limit': gas_limit, 'max_fee_per_gas': max_fee_per_gas, 'max_priority_fee_per_gas': max_priority_fee_per_gas, 'access_list': access_list})

    @staticmethod
    def evm_create2(source: 'H160', init: 'Any', salt: 'H256', value: 'U256', gas_limit: 'u64', max_fee_per_gas: 'U256', max_priority_fee_per_gas: 'Any', access_list: 'Any') -> Call:
        'Deploy a contract via CREATE2 as the bound H160. The outer PQ signature, nonce and ordinary transaction fees are checked by Executive; EVM gas is charged by the runner.'
        return Call('PqKeys', 'evm_create2', {'source': source, 'init': init, 'salt': salt, 'value': value, 'gas_limit': gas_limit, 'max_fee_per_gas': max_fee_per_gas, 'max_priority_fee_per_gas': max_priority_fee_per_gas, 'access_list': access_list})

    @staticmethod
    def governance_recover(target: 'RecoveryTarget', scheme: 'PqScheme', pq_public: 'BoundedVec') -> Call:
        'Root-only emergency recovery that binds or replaces a PQ key without an owner proof.  Supports accounts that lost their seed after an EC freeze, Safes / EVM smart contracts (preserving non-EIP-7702 contract bytecode while clearing any EIP-7702 delegation), and `EvmAliases` / `HashedAccounts` accounts. Available regardless of `EcFrozen`.'
        return Call('PqKeys', 'governance_recover', {'target': target, 'scheme': scheme, 'pq_public': pq_public})

    @staticmethod
    def migrate_h160_with_commitment(address: 'H160', commitment: 'KeyCommitment', proof: 'BoundedVec') -> Call:
        return Call('PqKeys', 'migrate_h160_with_commitment', {'address': address, 'commitment': commitment, 'proof': proof})

    @staticmethod
    def migrate_h160_with_proof(address: 'H160', descriptor: 'Descriptor', proof: 'BoundedVec') -> Call:
        'Self-authorizing EVM seed proof; active only during `EcFrozen`. Migrates the existing Ethereum H160 and its mapped account in place to a `HashedAccounts` V1 rotating Sr25519 or Ed25519 wallet.'
        return Call('PqKeys', 'migrate_h160_with_proof', {'address': address, 'descriptor': descriptor, 'proof': proof})

    @staticmethod
    def migrate_with_commitment(address: 'AccountId32', commitment: 'KeyCommitment', proof: 'BoundedVec') -> Call:
        'Commit to any supported target through the mini-secret proof. Legacy calls are retained.'
        return Call('PqKeys', 'migrate_with_commitment', {'address': address, 'commitment': commitment, 'proof': proof})

    @staticmethod
    def migrate_with_proof(address: 'AccountId32', descriptor: 'Descriptor', proof: 'BoundedVec') -> Call:
        'Self-authorizing mini-secret / SURI ownership proof; active only during `EcFrozen`. Migrates the existing permanent `AccountId` in place to a `HashedAccounts` V1 rotating Sr25519 or Ed25519 wallet. Pays no fee; `MaxMigrationsPerBlock` limits spam.'
        return Call('PqKeys', 'migrate_with_proof', {'address': address, 'descriptor': descriptor, 'proof': proof})

    @staticmethod
    def migrate_with_seed_commitment(address: 'AccountId32', statement: 'SeedStatement', commitment: 'KeyCommitment', proof: 'BoundedVec') -> Call:
        return Call('PqKeys', 'migrate_with_seed_commitment', {'address': address, 'statement': statement, 'commitment': commitment, 'proof': proof})

    @staticmethod
    def migrate_with_seed_proof(address: 'AccountId32', statement: 'SeedStatement', descriptor: 'Descriptor', proof: 'BoundedVec') -> Call:
        'Self-authorizing Ledger seed proof; active only during `EcFrozen`. Migrates the existing permanent `AccountId` in place to a `HashedAccounts` V1 rotating Sr25519 or Ed25519 wallet.'
        return Call('PqKeys', 'migrate_with_seed_proof', {'address': address, 'statement': statement, 'descriptor': descriptor, 'proof': proof})

    @staticmethod
    def set_ec_frozen(frozen: 'bool') -> Call:
        'Enable or disable classical-key account authentication and EC-signed binding. Existing proof-based migrations remain available in either state.'
        return Call('PqKeys', 'set_ec_frozen', {'frozen': frozen})


class Lending:
    """Call builders for the Lending pallet."""

    @staticmethod
    def close_buy_long(netuid: 'NetUid') -> Call:
        "Closes the caller's buying long: sells locked alpha to put the lifted TAO back into the pool and returns the rest to the caller's stake. No TAO is taken from the caller's free balance."
        return Call('Lending', 'close_buy_long', {'netuid': netuid})

    @staticmethod
    def close_buy_long_v2(netuid: 'NetUid', max_tao_in: 'u64') -> Call:
        "Closes the caller's buying long with an opt-in free-TAO top-up cap (`max_tao_in`) to cover any interest or principal shortfall when unlocked/sellable alpha is insufficient to repay `lifted_tao` + accrued interest without burning conviction-locked collateral."
        return Call('Lending', 'close_buy_long_v2', {'netuid': netuid, 'max_tao_in': max_tao_in})

    @staticmethod
    def close_long(netuid: 'NetUid') -> Call:
        "Closes the caller's whole long on `netuid`: settles the accrued interest from the collateral, takes the lifted TAO from the caller, puts it and the lifted alpha back into the pool and returns what is left of the collateral to the caller's stake."
        return Call('Lending', 'close_long', {'netuid': netuid})

    @staticmethod
    def close_short(netuid: 'NetUid', max_tao_in: 'u64') -> Call:
        "Closes the caller's whole short on `netuid`: settles the accrued interest, buys the minted alpha back for at most `max_tao_in`, burns it and refunds the rest of the custody."
        return Call('Lending', 'close_short', {'netuid': netuid, 'max_tao_in': max_tao_in})

    @staticmethod
    def open_buy_long(netuid: 'NetUid', lifted_tao: 'u64', collateral_alpha: 'u64', hotkey: 'AccountId32', min_alpha_out: 'u64') -> Call:
        "Opens a buying long: locks `collateral_alpha` of the caller's stake, lifts `lifted_tao` out of the pool and spends it buying alpha. The bought alpha is locked with the collateral. The caller does not receive the TAO. Refused if the buy returns less than `min_alpha_out`."
        return Call('Lending', 'open_buy_long', {'netuid': netuid, 'lifted_tao': lifted_tao, 'collateral_alpha': collateral_alpha, 'hotkey': hotkey, 'min_alpha_out': min_alpha_out})

    @staticmethod
    def open_long(netuid: 'NetUid', lifted_tao: 'u64', collateral_alpha: 'u64', hotkey: 'AccountId32') -> Call:
        "Opens a long on `netuid`: locks `collateral_alpha` of the caller's stake on `hotkey`, lifts `lifted_tao` and the matching alpha out of the pool and pays the TAO to the caller. The collateral is fixed here: it is never topped up."
        return Call('Lending', 'open_long', {'netuid': netuid, 'lifted_tao': lifted_tao, 'collateral_alpha': collateral_alpha, 'hotkey': hotkey})

    @staticmethod
    def open_short(netuid: 'NetUid', q: 'u64', collateral: 'u64', min_tao_out: 'u64') -> Call:
        "Opens a short on `netuid`: mints `q` alpha, sells it into the pool for at least `min_tao_out` and locks the proceeds with `collateral` in the position's custody."
        return Call('Lending', 'open_short', {'netuid': netuid, 'q': q, 'collateral': collateral, 'min_tao_out': min_tao_out})

    @staticmethod
    def open_short_with_root_stake(netuid: 'NetUid', q: 'u64', collateral: 'u64', min_tao_out: 'u64', hotkey: 'AccountId32') -> Call:
        "Opens a short on `netuid` as `open_short` does, with `collateral` locked out of the caller's root stake on `hotkey` instead of paid from its free balance. The stake stays staked and keeps earning root dividends; only `collateral` of it is locked. Custody holds the proceeds (and a lift-funded short's lifted TAO) alone."
        return Call('Lending', 'open_short_with_root_stake', {'netuid': netuid, 'q': q, 'collateral': collateral, 'min_tao_out': min_tao_out, 'hotkey': hotkey})

    @staticmethod
    def set_is_buy_longing_enabled(enabled: 'bool') -> Call:
        'Turns buying longs on or off. Open buying longs keep closing, paying interest, defaulting, expiring and settling at dissolution while it is off.'
        return Call('Lending', 'set_is_buy_longing_enabled', {'enabled': enabled})

    @staticmethod
    def set_is_longing_enabled(enabled: 'bool') -> Call:
        'Turns longing on or off: the one switch of `open_long`. Open longs keep closing, paying interest, defaulting, expiring and settling at dissolution while it is off.'
        return Call('Lending', 'set_is_longing_enabled', {'enabled': enabled})

    @staticmethod
    def set_is_shorting_enabled(enabled: 'bool') -> Call:
        'Turns shorting on or off: the one switch of `open_short`. Open shorts keep closing, paying interest, defaulting, expiring and settling at dissolution while it is off.'
        return Call('Lending', 'set_is_shorting_enabled', {'enabled': enabled})

    @staticmethod
    def set_lending_params(params: 'LendingParams') -> Call:
        'Replaces `LendingParams` at once.'
        return Call('Lending', 'set_lending_params', {'params': params})

    @staticmethod
    def set_long_params(params: 'LongParams') -> Call:
        'Replaces `LongParams` at once.'
        return Call('Lending', 'set_long_params', {'params': params})

    @staticmethod
    def set_long_yield_per_root_proportion(multiplier: 'u32') -> Call:
        'Sets the long-side multiplier on root proportion for the long staker yield: `y_long = multiplier × root_proportion`. Default 2.'
        return Call('Lending', 'set_long_yield_per_root_proportion', {'multiplier': multiplier})

    @staticmethod
    def set_max_positions_per_holder(limit: 'u32') -> Call:
        "Sets the active per-wallet position limit, within the encoded vector's bound."
        return Call('Lending', 'set_max_positions_per_holder', {'limit': limit})

    @staticmethod
    def set_short_funding(kind: 'ShortKind') -> Call:
        'Sets how new shorts are funded: lifted out of the pool or minted. Open shorts keep the kind they opened with.'
        return Call('Lending', 'set_short_funding', {'kind': kind})

    @staticmethod
    def set_short_params(params: 'ShortParams') -> Call:
        'Replaces `ShortParams` at once.'
        return Call('Lending', 'set_short_params', {'params': params})

    @staticmethod
    def set_short_yield_per_root_proportion(multiplier: 'u32') -> Call:
        'Sets the short-side multiplier on root proportion for the short staker yield: `y_short = multiplier × root_proportion`. Default 2.'
        return Call('Lending', 'set_short_yield_per_root_proportion', {'multiplier': multiplier})


class Tusd:
    """Call builders for the Tusd pallet."""

    @staticmethod
    def set_bridge(id: 'u32', route: 'BridgeRoute', mint_cap: 'TusdBalance', window_limit: 'TusdBalance', window_period: 'u32') -> Call:
        'Registers bridge `id`, or changes its mint cap and mint window. A new bridge starts disabled. A changed bridge keeps what it has outstanding, what its window has consumed and whether it is enabled.  The route of a bridge is set once. What a bridge has outstanding is backed by the stablecoin in the vault of its portal, and what it still has to pay out is paid by that portal: another portal could pay neither. A new portal is a new bridge.'
        return Call('Tusd', 'set_bridge', {'id': id, 'route': route, 'mint_cap': mint_cap, 'window_limit': window_limit, 'window_period': window_period})

    @staticmethod
    def set_bridge_enabled(id: 'u32', enabled: 'bool') -> Call:
        'Enables or disables bridge `id`. The pause origin may only disable.'
        return Call('Tusd', 'set_bridge_enabled', {'id': id, 'enabled': enabled})

    @staticmethod
    def transfer(dest: 'MultiAddress', amount: 'TusdBalance') -> Call:
        "Sends `amount` of the signer's tUSD to `dest`."
        return Call('Tusd', 'transfer', {'dest': dest, 'amount': amount})


class LiquidityBook:
    """Call builders for the LiquidityBook pallet."""

    @staticmethod
    def add_liquidity(bins: 'BoundedVec', expected_active: 'u32', max_drift: 'u32') -> Call:
        "Puts liquidity into bins: TAO into bins above the price, tUSD into bins below it, and into the active bin as much of its own mix as the deposit covers. The first deposit opens the pool at the bin of the oracle's price. Refused if the active bin is more than `max_drift` bins from `expected_active`."
        return Call('LiquidityBook', 'add_liquidity', {'bins': bins, 'expected_active': expected_active, 'max_drift': max_drift})

    @staticmethod
    def remove_liquidity(bins: 'BoundedVec', min_tao: 'TaoBalance', min_tusd: 'TusdBalance') -> Call:
        'Redeems shares of bins: their part of what each bin holds, at least `min_tao` and `min_tusd` in all. Open even while the pool is disabled.'
        return Call('LiquidityBook', 'remove_liquidity', {'bins': bins, 'min_tao': min_tao, 'min_tusd': min_tusd})

    @staticmethod
    def remove_protocol_liquidity(bins: 'BoundedVec', to: 'AccountId32') -> Call:
        "Redeems every share that the protocol holds in `bins` and pays what they redeem to `to`. The protocol's liquidity has no key: without this call its bins would hold places of the pool's list for good once the price leaves them."
        return Call('LiquidityBook', 'remove_protocol_liquidity', {'bins': bins, 'to': to})

    @staticmethod
    def set_enabled(enabled: 'bool') -> Call:
        'Enables or disables swaps and deposits. The pause origin may only disable.'
        return Call('LiquidityBook', 'set_enabled', {'enabled': enabled})

    @staticmethod
    def set_fee_parameters(fees: 'FeeParameters') -> Call:
        'Sets the parameters of the fee.'
        return Call('LiquidityBook', 'set_fee_parameters', {'fees': fees})

    @staticmethod
    def set_swap_caps(caps: 'SwapCaps') -> Call:
        'Sets the swap caps.'
        return Call('LiquidityBook', 'set_swap_caps', {'caps': caps})

    @staticmethod
    def swap_tao_for_tusd(amount_in: 'TaoBalance', min_out: 'TusdBalance') -> Call:
        "Swaps `amount_in` of the signer's TAO for at least `min_out` tUSD."
        return Call('LiquidityBook', 'swap_tao_for_tusd', {'amount_in': amount_in, 'min_out': min_out})

    @staticmethod
    def swap_tusd_for_tao(amount_in: 'TusdBalance', min_out: 'TaoBalance') -> Call:
        "Swaps `amount_in` of the signer's tUSD for at least `min_out` TAO."
        return Call('LiquidityBook', 'swap_tusd_for_tao', {'amount_in': amount_in, 'min_out': min_out})


class Rails:
    """Call builders for the Rails pallet."""

    @staticmethod
    def add_bridge_authority(key: 'H160') -> Call:
        'Registers a bridge validator by the Ethereum address of its bridge key. Only the admin. A new epoch begins: the portals learn the new set in a message that the set before the change signs.'
        return Call('Rails', 'add_bridge_authority', {'key': key})

    @staticmethod
    def adopt_tao_reserve() -> Call:
        'Moves the TAO of the old reserve into the TAO vault and stakes it on root. The canonical TAO of each bridge becomes as many shares. Once. Only the admin.'
        return Call('Rails', 'adopt_tao_reserve', {})

    @staticmethod
    def attest(attestation: 'Attestation', signature: 'Any') -> Call:
        "An attestation of a bridge validator: an unsigned transaction, signed by the validator's bridge key. See [`crate::transport`]. Free, admitted only as [`Pallet::validate_attestation`] allows.  The weight is that of an order that the attestation may complete and the hub settles; what it does not use is given back."
        return Call('Rails', 'attest', {'attestation': attestation, 'signature': signature})

    @staticmethod
    def attest_with_proof(attestation: 'Attestation', proof: 'AttestationProof') -> Call:
        'An attestation of a bridge validator with any proof that the policy takes ([`AttestationPolicy`]), as [`Pallet::attest`] otherwise.'
        return Call('Rails', 'attest_with_proof', {'attestation': attestation, 'proof': proof})

    @staticmethod
    def bridge_lock_gamma(hotkey: 'AccountId32', netuid: 'NetUid', dest_chain: 'OriginChain', recipient: 'BridgeRecipient', amount: 'GammaBalance') -> Call:
        "Reserved for lock-and-mint, which is not in this version: always fails.  It will move `amount` of the signer's gamma at `hotkey` on `netuid` into the escrow of `dest_chain` ([`BridgeEscrow`]) and have the wrapped gamma minted to `recipient` there. The call keeps its index and its arguments until then, so that it can be switched on without a change that breaks callers."
        return Call('Rails', 'bridge_lock_gamma', {'hotkey': hotkey, 'netuid': netuid, 'dest_chain': dest_chain, 'recipient': recipient, 'amount': amount})

    @staticmethod
    def bridge_out(bridge: 'u32', source: 'NativeAsset', amount: 'u64', destination: 'Destination', min_out: 'u64') -> Call:
        "Pays `amount` of the signer's TAO or tUSD for `destination`, delivered on the spoke of `bridge`: the stablecoin, canonical TAO or an alpha token. Fails as a whole if it would deliver less than `min_out`.  The weight is that of the heavier of two routes: a swap and a burn at the bridge, or a swap and a stake. Every other route does a part of one of them, but a purchase of a validator basket ([`Pallet::bridge_out_weight`])."
        return Call('Rails', 'bridge_out', {'bridge': bridge, 'source': source, 'amount': amount, 'destination': destination, 'min_out': min_out})

    @staticmethod
    def grant_slots(bridge: 'u32') -> Call:
        "Sends the portal of `bridge` the bridge's order limit in a message of its own, after the hub raised the limit as far as it has room. Anyone may call this, but only when it gives the portal slots that it does not have: the queue is not filled with messages that tell the portal nothing new.  The limit goes to a portal with the hub's payments. This is for a portal that is short of slots while no payment brings it the limit: at the start, after orders that needed no payment on the spoke, after the bridge's account was paid into, or while the payments that carry the limit do not arrive. The limit is a total, so a message that says it again gives the portal no slot twice.  Fails if no order slot of the bridge is out after that: the message would tell the portal nothing."
        return Call('Rails', 'grant_slots', {'bridge': bridge})

    @staticmethod
    def harvest_basket(basket: 'u16', validator: 'AccountId32') -> Call:
        "Claims what the stake of `basket` has earned at `validator`: its part of the validator's basket of subnet alpha is sold for TAO and staked at the validator. If the validator is not in the basket's list, as one that left it, that stake is unstaked to the basket's account, where it counts. Anyone may call this while the hub is not paused, and pays for the weight of the claim and of that unstake. What the basket holds more enters its index evenly over one basket period.  At a validator of the basket's list, a claim that would bring less than [`Config::MinHarvest`] fails with [`Error::HarvestTooSmall`] and changes nothing. A claim that the staking pallet does not carry out, because it is below the pallet's own least, uses up nothing: the harvest succeeds and brings nothing."
        return Call('Rails', 'harvest_basket', {'basket': basket, 'validator': validator})

    @staticmethod
    def harvest_tao() -> Call:
        "Claims what the TAO vault's stake earned and sends the bridges the totals. Anyone, unless the hub is paused, once in [`TaoHarvestPeriod`] blocks and at least [`MIN_TAO_HARVEST_GAP`] blocks after the last harvest: each harvest sends every bridge a message and locks what it brought for a basket period, so a harvest in every block would fill the queues and hold the yield back.  While the vault has stake, a claim that would bring less than [`Config::MinHarvest`] fails with [`Error::HarvestTooSmall`] and changes nothing. A claim that the staking pallet does not carry out uses up nothing: the harvest succeeds and brings nothing."
        return Call('Rails', 'harvest_tao', {})

    @staticmethod
    def list_basket(basket: 'u16', bridge: 'u32', address: 'H160') -> Call:
        "Lists the token of `basket` on the spoke of `bridge`: enters it in the registry at `address`, under the basket's name, and tells the spoke to create it. The portal creates the token at its own address for the basket (`Portal.basketTokenAddress`). If `address` is another, the portal reports the difference and [`Pallet::register_token`] corrects the registry. Only the admin."
        return Call('Rails', 'list_basket', {'basket': basket, 'bridge': bridge, 'address': address})

    @staticmethod
    def list_market(netuid: 'NetUid', bridge: 'u32', address: 'H160') -> Call:
        'Lists the alpha token of `netuid` on the spoke of `bridge`: enters it in the registry at `address`, under the name the subnet published on chain, and tells the spoke to create it. The portal creates the token at its own address for the subnet (`Portal.alphaTokenAddress`). If `address` is another, the portal reports the difference and [`Pallet::register_token`] corrects the registry.'
        return Call('Rails', 'list_market', {'netuid': netuid, 'bridge': bridge, 'address': address})

    @staticmethod
    def open_market(netuid: 'NetUid', cap: 'AlphaBalance') -> Call:
        "Opens a market for the subnet at `netuid`: opens its index hotkey, owned by the market's vault, and lets the vault hold up to `cap` alpha."
        return Call('Rails', 'open_market', {'netuid': netuid, 'cap': cap})

    @staticmethod
    def pay_treasury(to: 'AccountId32', tusd: 'TusdBalance') -> Call:
        'Pays `tusd` of what the treasury holds ([`Pallet::treasury_account`]) to `to`. The treasury has no key: only the admin moves what it holds.'
        return Call('Rails', 'pay_treasury', {'to': to, 'tusd': tusd})

    @staticmethod
    def rebalance_basket(basket: 'u16') -> Call:
        'Rebalances `basket`: moves stake from the validators above their targets to those below, and stakes what is idle. Anyone may call this, once in a basket period, while the hub is not paused. Fails as a whole if it would lose more of what it moves than the limit.'
        return Call('Rails', 'rebalance_basket', {'basket': basket})

    @staticmethod
    def register_token(bridge: 'u32', asset: 'SpokeAsset', address: 'H160') -> Call:
        'Enters in the registry the contract that stands for the stablecoin or for canonical TAO on the spoke of `bridge`, or corrects the address of an alpha token. An alpha token enters through [`Pallet::list_market`], which also has the spoke create it; this call only changes the address the registry shows for it.'
        return Call('Rails', 'register_token', {'bridge': bridge, 'asset': asset, 'address': address})

    @staticmethod
    def remove_bridge_authority(key: 'H160') -> Call:
        'Removes a bridge validator. Only the admin. A threshold above the number of validators left falls to that number. The last validator stays: add another first.'
        return Call('Rails', 'remove_bridge_authority', {'key': key})

    @staticmethod
    def replace_bridge_authority(old: 'H160', new: 'H160') -> Call:
        'Replaces the bridge validator `old` with `new` in one change of the set. Only the admin. The set keeps its size and its threshold: adding a validator and then removing one would raise the threshold, and each replacement would bring it closer to every validator.'
        return Call('Rails', 'replace_bridge_authority', {'old': old, 'new': new})

    @staticmethod
    def retire_epochs(bridge: 'u32', below: 'u32', heir: 'u32') -> Call:
        "Has the set of epoch `heir` sign again every message to the portal of `bridge` that a set of an epoch below `below` signs and that is not delivered. Only the admin, when keys of a set that left may be lost, together with the portal's owner retiring the same epochs on the spoke (`RailsIsm.retire(below, heir)`): from then the old keys sign nothing that the portal takes. The heir is a set of an epoch from `below` to the one in force."
        return Call('Rails', 'retire_epochs', {'bridge': bridge, 'below': below, 'heir': heir})

    @staticmethod
    def send_bridge_limits(bridge: 'u32', netuid: 'Any') -> Call:
        "Sends the portal of `bridge` the limits of its chain as they are now: the chain's limits, or with `netuid` the hourly rate of that subnet. Only the admin: messages are free, and a free call that anyone could repeat would fill the bridge's queue.  This is for a portal that does not have the hub's limits: a new portal, or one whose message was not queued or did not arrive. The message says the version of the limits as it is now, so a portal that has them already changes nothing."
        return Call('Rails', 'send_bridge_limits', {'bridge': bridge, 'netuid': netuid})

    @staticmethod
    def set_alpha_token_code(bridge: 'u32', code: 'H256') -> Call:
        'Sets the keccak hash of the creation code of the alpha token that the portal of `bridge` creates (`keccak256(type(AlphaToken).creationCode)`). With it the hub knows where each token will be, and lists markets on the bridge by itself. Only the admin.'
        return Call('Rails', 'set_alpha_token_code', {'bridge': bridge, 'code': code})

    @staticmethod
    def set_attestation_policy(policy: 'AttestationPolicy') -> Call:
        'Sets which proofs of attestation the hub takes. Only the admin. A policy that asks for post-quantum signatures needs a key for every bridge validator.'
        return Call('Rails', 'set_attestation_policy', {'policy': policy})

    @staticmethod
    def set_basket_blocked(validator: 'AccountId32', blocked: 'bool') -> Call:
        'Puts a root validator on the blocklist of the baskets, or takes it off. The hub opens no basket for a validator on the list, and its basket takes sales only. Only the admin.'
        return Call('Rails', 'set_basket_blocked', {'validator': validator, 'blocked': blocked})

    @staticmethod
    def set_basket_cap(basket: 'u16', cap: 'TaoBalance') -> Call:
        'Sets the most TAO that `basket` may hold after a purchase. Only the admin.'
        return Call('Rails', 'set_basket_cap', {'basket': basket, 'cap': cap})

    @staticmethod
    def set_basket_rules(rules: 'BasketRules') -> Call:
        'Sets the rules by which the hub opens a basket for each root validator and lists it on the bridges. Only the admin.'
        return Call('Rails', 'set_basket_rules', {'rules': rules})

    @staticmethod
    def set_basket_token_code(bridge: 'u32', code: 'H160') -> Call:
        'Sets the address of the basket token code that the portal of `bridge` clones for each basket (`Portal.basketCode`). With it the hub knows where each token will be, and lists baskets on the bridge by itself. Only the admin.'
        return Call('Rails', 'set_basket_token_code', {'bridge': bridge, 'code': code})

    @staticmethod
    def set_beta_allowlist(enabled: 'bool') -> Call:
        'Turns the beta allowlist on or off: while it is on, the hub settles only the orders of the payers on it. Only the admin.'
        return Call('Rails', 'set_beta_allowlist', {'enabled': enabled})

    @staticmethod
    def set_beta_payers(payers: 'BoundedVec', allowed: 'bool') -> Call:
        'Puts `payers` on the beta allowlist, or takes them off it if not `allowed`. Only the admin.'
        return Call('Rails', 'set_beta_payers', {'payers': payers, 'allowed': allowed})

    @staticmethod
    def set_bridge_limits(chain: 'OriginChain', limits: 'ChainLimits') -> Call:
        "Sets the limits on what the bridges of `chain` carry, in dollars with 9 decimals: the escrow cap, the limit of one message, and the hourly rates of the chain and of each subnet ([`ChainLimits`]). Only the admin.  The limits hold on the hub from this block: a lower limit at once, and a window keeps what it has admitted. The hub also queues a message that takes the limits to every portal of the chain, so that each portal can refuse a deposit before it takes the funds. Where a portal's queue or account has no room for that message, the call does not fail: the limits must hold on the hub whatever the state of a queue. It reports the bridge ([`Event::BridgeLimitsNotSent`]), and anyone can have the limits sent later ([`Pallet::send_bridge_limits`])."
        return Call('Rails', 'set_bridge_limits', {'chain': chain, 'limits': limits})

    @staticmethod
    def set_bridge_mailbox(bridge: 'u32', mailbox: 'H160') -> Call:
        "Sets the Hyperlane Mailbox that delivers the hub's messages to the portal of `bridge`: the validators read from it which messages were delivered. Only the admin."
        return Call('Rails', 'set_bridge_mailbox', {'bridge': bridge, 'mailbox': mailbox})

    @staticmethod
    def set_bridge_netuid_limit(chain: 'OriginChain', netuid: 'NetUid', hourly: 'Any') -> Call:
        "Gives the subnet at `netuid` an hourly rate of its own on `chain`, for each direction, or with `None` the rate that the chain's limits give every subnet. Only the admin. As [`Pallet::set_bridge_limits`], it holds on the hub at once and goes to every portal of the chain in a message."
        return Call('Rails', 'set_bridge_netuid_limit', {'chain': chain, 'netuid': netuid, 'hourly': hourly})

    @staticmethod
    def set_bridge_threshold(threshold: 'u32') -> Call:
        'Sets how many bridge validators must agree: any number from one to their number. Only the admin.'
        return Call('Rails', 'set_bridge_threshold', {'threshold': threshold})

    @staticmethod
    def set_chain_confirmations(chain: 'OriginChain', confirmations: 'Confirmations') -> Call:
        'Sets how long the bridge validators wait on `chain` before they attest what happened there. Only the admin.'
        return Call('Rails', 'set_chain_confirmations', {'chain': chain, 'confirmations': confirmations})

    @staticmethod
    def set_guardian(guardian: 'Any') -> Call:
        'Sets the account that may pause the rails, or removes it.'
        return Call('Rails', 'set_guardian', {'guardian': guardian})

    @staticmethod
    def set_market_blocked(netuid: 'NetUid', blocked: 'bool') -> Call:
        'Blocks the market of the subnet at `netuid`, or lets it be again: the market of its latest registration, or the market of that id. A blocked market takes no purchase, and the hub does not open or list it by itself; holders can sell. Only the admin.'
        return Call('Rails', 'set_market_blocked', {'netuid': netuid, 'blocked': blocked})

    @staticmethod
    def set_market_cap(netuid: 'NetUid', cap: 'AlphaBalance') -> Call:
        'Sets the most alpha the vault of `netuid` may hold after a purchase.'
        return Call('Rails', 'set_market_cap', {'netuid': netuid, 'cap': cap})

    @staticmethod
    def set_market_rules(rules: 'MarketRules') -> Call:
        'Sets the rules by which the hub opens and lists the markets of subnets by itself. Only the admin.'
        return Call('Rails', 'set_market_rules', {'rules': rules})

    @staticmethod
    def set_max_order_slots(bridge: 'u32', max: 'u32') -> Call:
        "Sets the most order slots of `bridge` that are out at one time: the most orders that the bridge's portal can have on their way before an answer arrives. The hub keeps a place in the bridge's queue and a reserve for each, so set it well below the queue's size. Lowering it takes no slot back: the hub does not raise the bridge's order limit until fewer are out.  Fails unless `max` is below the places of the queue ([`Config::MaxOutbox`]). The slots that are out keep their places while the queue is empty. If they took every place, the hub could not queue the message that tells the portal its order limit again, and a portal that missed the limit would stay without slots."
        return Call('Rails', 'set_max_order_slots', {'bridge': bridge, 'max': max})

    @staticmethod
    def set_paused(paused: 'bool') -> Call:
        'Pauses or resumes the hub. The pause origin may only pause.'
        return Call('Rails', 'set_paused', {'paused': paused})

    @staticmethod
    def set_pq_key(validator: 'H160', key: 'Any') -> Call:
        'Sets the post-quantum key of the bridge validator `validator`, or removes it. Only the admin. While the policy asks for post-quantum signatures, a validator of the set keeps one.'
        return Call('Rails', 'set_pq_key', {'validator': validator, 'key': key})

    @staticmethod
    def set_tao_cap(bridge: 'u32', cap: 'TaoBalance') -> Call:
        'Sets the most canonical TAO the spoke of `bridge` may have outstanding.'
        return Call('Rails', 'set_tao_cap', {'bridge': bridge, 'cap': cap})

    @staticmethod
    def set_tao_harvest_period(period: 'u32') -> Call:
        'Sets every how many blocks the hub harvests the TAO vault on idle. Zero: only by [`Pallet::harvest_tao`]. Only the admin.'
        return Call('Rails', 'set_tao_harvest_period', {'period': period})

    @staticmethod
    def set_totals_policy(policy: 'TotalsPolicy') -> Call:
        'Sets when the hub sends the totals of the tokens ([`TotalsPolicy`]). A period of zero sends every change. Only the admin.'
        return Call('Rails', 'set_totals_policy', {'policy': policy})

    @staticmethod
    def set_tusd_fee(chain: 'OriginChain', basis_points: 'u16') -> Call:
        'Sets what the hub keeps for the treasury, in basis points, of a deposit of the stablecoin of `chain` for tUSD on Bittensor and of an exit of tUSD to the stablecoin on `chain` ([`TusdFee`]). Only the admin.'
        return Call('Rails', 'set_tusd_fee', {'chain': chain, 'basis_points': basis_points})

    @staticmethod
    def skip_order(bridge: 'u32', nonce: 'u64') -> Call:
        'Passes over the next order of `bridge` without reading it, so that the orders behind it can settle. For an order that the validators cannot agree on or the hub cannot decode: what its payer locked stays on the spoke and has to be returned by governance.'
        return Call('Rails', 'skip_order', {'bridge': bridge, 'nonce': nonce})

    @staticmethod
    def start(target: 'StartTarget') -> Call:
        "Starts the bridges of `target`: every bridge, those of one chain, or one. Only the admin. A bridge starts disabled on Bittensor and on its chain; from this call the hub takes its orders, and the portal takes orders once the start message that this queues reaches it, with the chain's limits and the bridge's first order slots. A bridge starts once: a bridge that a guardian disabled after its start stays disabled. Fails if no bridge of the target was waiting to start, or if no bridge validator is set."
        return Call('Rails', 'start', {'target': target})
