use super::*;
use sp_runtime::traits::Bounded;

/// Whitelisted Substrate pallets whose raw storage keys may be queried by `StorageCompare`.
///
/// Explicitly excludes internal consensus/system/queue pallets (`System`, `Aura`, `Babe`,
/// `Grandpa`, `Session`, `MevShield`, `TransactionPayment`, `Utility`) so user predicates
/// read domain state rather than internal consensus or queue bookkeeping.
const AUTHORIZED_STORAGE_PALLETS: &[&[u8]] = &[
    b"SubtensorModule",
    b"Swap",
    b"Balances",
    b"Proxy",
    b"Scheduler",
    b"Drand",
    b"Crowdloan",
    b"Sudo",
    b"Multisig",
    b"Timestamp",
    b"Commitments",
    b"EVM",
    b"Registry",
];

/// Returns `true` iff `key` is a valid, bounded storage key targeting one of the
/// whitelisted domain pallets (`twox_128(pallet_name) ++ twox_128(storage_item) ++ ...`).
pub fn is_authorized_storage_key(key: &[u8]) -> bool {
    let max_len = usize::try_from(MAX_CONDITION_STORAGE_KEY_BYTES).unwrap_or(128);
    if key.len() < 32 || key.len() > max_len {
        return false;
    }
    let prefix = &key[..16];
    AUTHORIZED_STORAGE_PALLETS
        .iter()
        .any(|pallet| twox_128(pallet).as_slice() == prefix)
}

/// Evaluate a native `StorageCompare` predicate directly against Substrate storage
/// using a fixed-size stack buffer (no heap allocation of unbounded values).
pub fn evaluate_storage_compare(key: &[u8], op: &StorageCompareOp) -> ConditionEvalOutcome {
    if !is_authorized_storage_key(key) {
        return ConditionEvalOutcome::Error;
    }
    match op {
        StorageCompareOp::Exists => {
            if sp_io::storage::exists(key) {
                ConditionEvalOutcome::True
            } else {
                ConditionEvalOutcome::False
            }
        }
        StorageCompareOp::NotExists => {
            if sp_io::storage::exists(key) {
                ConditionEvalOutcome::False
            } else {
                ConditionEvalOutcome::True
            }
        }
        StorageCompareOp::EqBytes(expected) => {
            let mut buf = [0u8; MAX_CONDITION_COMPARE_BYTES as usize];
            match sp_io::storage::read(key, &mut buf, 0) {
                None => ConditionEvalOutcome::False,
                Some(total_len) => {
                    let expected_slice = expected.as_slice();
                    if usize::try_from(total_len) == Ok(expected_slice.len())
                        && expected_slice.len() <= buf.len()
                        && &buf[..expected_slice.len()] == expected_slice
                    {
                        ConditionEvalOutcome::True
                    } else {
                        ConditionEvalOutcome::False
                    }
                }
            }
        }
        StorageCompareOp::U64 { op, value } => {
            let mut buf = [0u8; 8];
            match sp_io::storage::read(key, &mut buf, 0) {
                None => ConditionEvalOutcome::False,
                Some(8) => {
                    if op.eval_u64(u64::from_le_bytes(buf), *value) {
                        ConditionEvalOutcome::True
                    } else {
                        ConditionEvalOutcome::False
                    }
                }
                Some(_) => ConditionEvalOutcome::Error,
            }
        }
        StorageCompareOp::U128 { op, value } => {
            let mut buf = [0u8; 16];
            match sp_io::storage::read(key, &mut buf, 0) {
                None => ConditionEvalOutcome::False,
                Some(16) => {
                    if op.eval_u128(u128::from_le_bytes(buf), *value) {
                        ConditionEvalOutcome::True
                    } else {
                        ConditionEvalOutcome::False
                    }
                }
                Some(_) => ConditionEvalOutcome::Error,
            }
        }
    }
}

/// Validate a single non-recursive leaf predicate and return `(worst_case_weight, gas_budget)`.
pub fn validate_leaf_and_weight(
    leaf: &ConditionalLeaf,
    allow_evm: bool,
) -> Result<(Weight, u64), ConditionValidationError> {
    match leaf {
        ConditionalLeaf::AtBlock { .. } => Ok((leaf.estimated_eval_weight(), 0)),
        ConditionalLeaf::StorageCompare { key, .. } => {
            if !is_authorized_storage_key(key.as_slice()) {
                return Err(ConditionValidationError::InvalidCondition);
            }
            Ok((leaf.estimated_eval_weight(), 0))
        }
        ConditionalLeaf::EvmStaticCall {
            target, gas_limit, ..
        } => {
            if !allow_evm {
                return Err(ConditionValidationError::UnsupportedCondition);
            }
            if *target == sp_core::H160::zero()
                || *gas_limit == 0
                || *gas_limit > MAX_CONDITION_GAS_LIMIT
            {
                return Err(ConditionValidationError::InvalidCondition);
            }
            Ok((leaf.estimated_eval_weight(), *gas_limit))
        }
    }
}

/// Default condition validator usable by tests and non-EVM runtimes.
pub fn validate_default_condition_and_weight(
    condition: &ConditionalIbeCondition,
    allow_evm: bool,
) -> Result<Weight, ConditionValidationError> {
    match condition {
        ConditionalIbeCondition::AtBlock { .. } => Ok(condition.estimated_eval_weight()),
        ConditionalIbeCondition::StorageCompare { key, .. } => {
            if !is_authorized_storage_key(key.as_slice()) {
                return Err(ConditionValidationError::InvalidCondition);
            }
            Ok(condition.estimated_eval_weight())
        }
        ConditionalIbeCondition::EvmStaticCall {
            target, gas_limit, ..
        } => {
            if !allow_evm {
                return Err(ConditionValidationError::UnsupportedCondition);
            }
            if *target == sp_core::H160::zero()
                || *gas_limit == 0
                || *gas_limit > MAX_CONDITION_GAS_LIMIT
            {
                return Err(ConditionValidationError::InvalidCondition);
            }
            Ok(condition.estimated_eval_weight())
        }
        ConditionalIbeCondition::Combinator { op, leaves } => {
            if leaves.is_empty() {
                return Err(ConditionValidationError::InvalidCondition);
            }
            if *op == CombinatorOp::Not && leaves.len() != 1 {
                return Err(ConditionValidationError::InvalidCondition);
            }
            let mut total_weight = Weight::from_parts(CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME, 0);
            let mut total_gas = 0u64;
            for leaf in leaves.iter() {
                let (leaf_weight, leaf_gas) = validate_leaf_and_weight(leaf, allow_evm)?;
                total_weight = total_weight.saturating_add(leaf_weight);
                total_gas = total_gas
                    .checked_add(leaf_gas)
                    .ok_or(ConditionValidationError::InvalidCondition)?;
                if total_gas > MAX_CONDITION_GAS_LIMIT {
                    return Err(ConditionValidationError::InvalidCondition);
                }
            }
            Ok(total_weight)
        }
    }
}

/// Short-circuiting evaluator shared by default and runtime condition evaluators.
pub fn evaluate_combinator<F>(
    op: CombinatorOp,
    leaves: &[ConditionalLeaf],
    mut eval_leaf: F,
) -> (ConditionEvalOutcome, Weight)
where
    F: FnMut(&ConditionalLeaf) -> (ConditionEvalOutcome, Weight),
{
    let mut consumed = Weight::from_parts(CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME, 0);
    if leaves.is_empty() {
        return (ConditionEvalOutcome::Error, consumed);
    }
    match op {
        CombinatorOp::Not => {
            if leaves.len() != 1 {
                return (ConditionEvalOutcome::Error, consumed);
            }
            let (outcome, w) = eval_leaf(&leaves[0]);
            consumed = consumed.saturating_add(w);
            let inverted = match outcome {
                ConditionEvalOutcome::True => ConditionEvalOutcome::False,
                ConditionEvalOutcome::False => ConditionEvalOutcome::True,
                ConditionEvalOutcome::Error => ConditionEvalOutcome::Error,
            };
            (inverted, consumed)
        }
        CombinatorOp::All => {
            for leaf in leaves {
                let (outcome, w) = eval_leaf(leaf);
                consumed = consumed.saturating_add(w);
                match outcome {
                    ConditionEvalOutcome::True => {}
                    ConditionEvalOutcome::False => return (ConditionEvalOutcome::False, consumed),
                    ConditionEvalOutcome::Error => return (ConditionEvalOutcome::Error, consumed),
                }
            }
            (ConditionEvalOutcome::True, consumed)
        }
        CombinatorOp::Any => {
            let mut saw_error = false;
            for leaf in leaves {
                let (outcome, w) = eval_leaf(leaf);
                consumed = consumed.saturating_add(w);
                match outcome {
                    ConditionEvalOutcome::True => return (ConditionEvalOutcome::True, consumed),
                    ConditionEvalOutcome::False => {}
                    ConditionEvalOutcome::Error => saw_error = true,
                }
            }
            let final_outcome = if saw_error {
                ConditionEvalOutcome::Error
            } else {
                ConditionEvalOutcome::False
            };
            (final_outcome, consumed)
        }
    }
}

/// Default condition evaluator (`AtBlock`, `StorageCompare`, and non-EVM `Combinator`).
pub fn evaluate_default_condition(
    condition: &ConditionalIbeCondition,
    now: u64,
) -> (ConditionEvalOutcome, Weight) {
    match condition {
        ConditionalIbeCondition::AtBlock { block } => {
            let outcome = if now >= *block {
                ConditionEvalOutcome::True
            } else {
                ConditionEvalOutcome::False
            };
            (outcome, condition.estimated_eval_weight())
        }
        ConditionalIbeCondition::StorageCompare { key, op } => (
            evaluate_storage_compare(key.as_slice(), op),
            condition.estimated_eval_weight(),
        ),
        ConditionalIbeCondition::EvmStaticCall { .. } => (
            ConditionEvalOutcome::Error,
            Weight::from_parts(CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME, 0),
        ),
        ConditionalIbeCondition::Combinator { op, leaves } => {
            evaluate_combinator(*op, leaves.as_slice(), |leaf| match leaf {
                ConditionalLeaf::AtBlock { block } => {
                    let outcome = if now >= *block {
                        ConditionEvalOutcome::True
                    } else {
                        ConditionEvalOutcome::False
                    };
                    (outcome, leaf.estimated_eval_weight())
                }
                ConditionalLeaf::StorageCompare { key, op } => (
                    evaluate_storage_compare(key.as_slice(), op),
                    leaf.estimated_eval_weight(),
                ),
                ConditionalLeaf::EvmStaticCall { .. } => (
                    ConditionEvalOutcome::Error,
                    Weight::from_parts(CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME, 0),
                ),
            })
        }
    }
}

impl<T: Config> Pallet<T> {
    pub fn conditional_encrypted_submission_weight(
        condition: &ConditionalIbeCondition,
        lifetime_blocks: u32,
    ) -> Weight {
        Self::conditional_encrypted_submission_weight_for_len_and_mode(
            0,
            condition,
            lifetime_blocks,
            TriggerMode::AutoPoll,
        )
    }

    pub fn conditional_encrypted_submission_weight_for_len(
        ciphertext_len: usize,
        condition: &ConditionalIbeCondition,
        lifetime_blocks: u32,
    ) -> Weight {
        Self::conditional_encrypted_submission_weight_for_len_and_mode(
            ciphertext_len,
            condition,
            lifetime_blocks,
            TriggerMode::AutoPoll,
        )
    }

    pub fn conditional_encrypted_submission_weight_for_len_and_mode(
        ciphertext_len: usize,
        condition: &ConditionalIbeCondition,
        lifetime_blocks: u32,
        trigger_mode: TriggerMode,
    ) -> Weight {
        let lifetime = u64::from(lifetime_blocks);
        let db_read_per_block = T::DbWeight::get().reads(1);
        let per_eval_weight = condition
            .estimated_eval_weight()
            .saturating_add(db_read_per_block);

        let eval_weight = match trigger_mode {
            TriggerMode::AutoPoll => per_eval_weight.saturating_mul(lifetime),
            // KeeperTriggered entries consume zero per-block on_initialize CPU until triggered.
            TriggerMode::KeeperTriggered { .. } => per_eval_weight,
        };

        let stored_entry_bytes = u64::try_from(ciphertext_len)
            .unwrap_or(u64::MAX)
            .saturating_add(condition.encoded_condition_len())
            .saturating_add(192);
        let storage_rent_ref_time = stored_entry_bytes
            .saturating_mul(lifetime)
            .saturating_mul(CONDITIONAL_IBE_STORAGE_RENT_WEIGHT_PER_BYTE_BLOCK);
        let committee_premium_ref_time =
            CONDITIONAL_IBE_COMMITTEE_PREMIUM_WEIGHT_REF_TIME.saturating_mul(lifetime);
        let variable_weight = eval_weight.saturating_add(Weight::from_parts(
            storage_rent_ref_time.saturating_add(committee_premium_ref_time),
            stored_entry_bytes.saturating_mul(lifetime),
        ));

        let base_unit = Self::ibe_encrypted_submission_base_weight();
        let base = match trigger_mode {
            TriggerMode::AutoPoll => {
                let auto_poll_count = PendingConditionalIbeQueue::<T>::count()
                    .saturating_sub(PendingKeeperConditionalCount::<T>::get());
                let count_priced = queue_depth_priced_weight(
                    base_unit,
                    auto_poll_count,
                    MaxPendingExtrinsicsLimit::<T>::get(),
                );
                let active_ms =
                    u32::try_from(ActiveAutoPollWeight::<T>::get().ref_time() / 1_000_000)
                        .unwrap_or(u32::MAX);
                let max_ms = u32::try_from(MAX_CONDITIONAL_AUTOPOLL_WEIGHT_PER_BLOCK / 1_000_000)
                    .unwrap_or(u32::MAX);
                let budget_priced = queue_depth_priced_weight(base_unit, active_ms, max_ms);
                Weight::from_parts(
                    count_priced.ref_time().max(budget_priced.ref_time()),
                    count_priced.proof_size().max(budget_priced.proof_size()),
                )
            }
            TriggerMode::KeeperTriggered { .. } => queue_depth_priced_weight(
                base_unit,
                PendingKeeperConditionalCount::<T>::get(),
                MAX_KEEPER_CONDITIONAL_ENTRIES,
            ),
        }
        .saturating_add(T::DbWeight::get().reads(3));

        base.saturating_add(variable_weight)
    }

    pub fn trigger_conditional_weight(index: u32) -> Weight {
        let eval_weight = PendingConditionalIbeQueue::<T>::get(index)
            .map(|entry| entry.eval_weight)
            .unwrap_or_else(|| Weight::from_parts(CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME, 0));
        T::WeightInfo::set_max_pending_extrinsics_number()
            .saturating_add(T::DbWeight::get().reads_writes(6, 6))
            .saturating_add(eval_weight)
    }

    pub(crate) fn reserve_conditional_ibe_submission_deposit(
        index: u32,
        who: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> DispatchResult {
        if amount.is_zero() {
            return Ok(());
        }
        T::Currency::reserve(who, amount)?;
        PendingConditionalIbeSubmissionDeposits::<T>::insert(index, (who.clone(), amount));
        Self::deposit_event(Event::IbeSubmissionDepositReserved {
            index,
            who: who.clone(),
            amount,
        });
        Ok(())
    }

    pub(crate) fn refund_conditional_ibe_submission_deposit(index: u32) {
        let Some((who, amount)) = PendingConditionalIbeSubmissionDeposits::<T>::take(index) else {
            return;
        };
        if amount.is_zero() {
            return;
        }
        let _ = T::Currency::unreserve(&who, amount);
        Self::deposit_event(Event::IbeSubmissionDepositRefunded { index, who, amount });
    }

    pub(crate) fn forfeit_conditional_ibe_submission_deposit(index: u32) {
        let Some((who, amount)) = PendingConditionalIbeSubmissionDeposits::<T>::take(index) else {
            return;
        };
        if amount.is_zero() {
            return;
        }
        let (_slashed, unslashed) = T::Currency::slash_reserved(&who, amount);
        if !unslashed.is_zero() {
            let _ = T::Currency::unreserve(&who, unslashed);
        }
        Self::deposit_event(Event::IbeSubmissionDepositForfeited { index, who, amount });
    }

    pub(crate) fn reserve_conditional_keeper_bounty(
        index: u32,
        who: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> DispatchResult {
        if amount.is_zero() {
            return Ok(());
        }
        T::Currency::reserve(who, amount)?;
        PendingConditionalIbeKeeperBounties::<T>::insert(index, (who.clone(), amount));
        Ok(())
    }

    pub(crate) fn refund_conditional_keeper_bounty(index: u32) {
        let Some((who, amount)) = PendingConditionalIbeKeeperBounties::<T>::take(index) else {
            return;
        };
        if amount.is_zero() {
            return;
        }
        let _ = T::Currency::unreserve(&who, amount);
    }

    pub(crate) fn pay_conditional_keeper_bounty(index: u32, recipient: &T::AccountId) {
        let Some((owner, amount)) = PendingConditionalIbeKeeperBounties::<T>::take(index) else {
            return;
        };
        if amount.is_zero() {
            return;
        }
        if &owner == recipient {
            let _ = T::Currency::unreserve(&owner, amount);
            return;
        }
        if T::Currency::repatriate_reserved(&owner, recipient, amount, BalanceStatus::Free).is_err()
        {
            // Fallback ensures submitter funds are never permanently stranded in `reserved`.
            let _ = T::Currency::unreserve(&owner, amount);
        }
    }

    pub(crate) fn conditional_entry_effective_expiry(entry: &PendingConditionalIbe<T>) -> u64 {
        if entry.condition.uses_conditional_identity()
            && let ConditionalEntryState::Fired { fired_at } = entry.state
        {
            return entry
                .expires_at
                .max(fired_at.saturating_add(MAX_CONDITIONAL_PREEMPTION_GRACE_BLOCKS));
        }
        entry.expires_at
    }

    pub(crate) fn remove_conditional_ibe_entry(index: u32) -> Option<PendingConditionalIbe<T>> {
        let entry = PendingConditionalIbeQueue::<T>::take(index)?;
        ActiveConditionalWatchlist::<T>::remove(index);
        PendingConditionalIbeCommitments::<T>::remove((&entry.who, entry.commitment));
        let remaining = PendingConditionalIbeBySubmitter::<T>::get(&entry.who).saturating_sub(1);
        if remaining == 0 {
            PendingConditionalIbeBySubmitter::<T>::remove(&entry.who);
        } else {
            PendingConditionalIbeBySubmitter::<T>::insert(&entry.who, remaining);
        }
        if matches!(entry.trigger_mode, TriggerMode::KeeperTriggered { .. }) {
            PendingKeeperConditionalCount::<T>::mutate(|c| *c = c.saturating_sub(1));
        }
        if entry.trigger_mode == TriggerMode::AutoPoll
            && entry.state == ConditionalEntryState::Pending
        {
            ActiveAutoPollWeight::<T>::mutate(|w| *w = w.saturating_sub(entry.eval_weight));
        }
        if entry.condition.uses_conditional_identity()
            && matches!(entry.state, ConditionalEntryState::Fired { .. })
        {
            let key = conditional_key_storage_key(
                entry.epoch,
                entry.key_id,
                entry.target_block,
                entry.condition_hash,
            );
            if let Some((fired_at, count)) = FiredConditionalIdentities::<T>::get(key) {
                if count <= 1 {
                    FiredConditionalIdentities::<T>::remove(key);
                } else {
                    FiredConditionalIdentities::<T>::insert(key, (fired_at, count - 1));
                }
            }
        }
        Some(entry)
    }

    pub(crate) fn mark_conditional_entry_fired(
        index: u32,
        mut entry: PendingConditionalIbe<T>,
        now: u64,
        triggered_by: Option<T::AccountId>,
    ) {
        if entry.trigger_mode == TriggerMode::AutoPoll
            && entry.state == ConditionalEntryState::Pending
        {
            ActiveAutoPollWeight::<T>::mutate(|w| *w = w.saturating_sub(entry.eval_weight));
        }
        entry.state = ConditionalEntryState::Fired { fired_at: now };
        entry.consecutive_eval_errors = 0;
        ActiveConditionalWatchlist::<T>::insert(index, ());
        if entry.condition.uses_conditional_identity() {
            let key = conditional_key_storage_key(
                entry.epoch,
                entry.key_id,
                entry.target_block,
                entry.condition_hash,
            );
            FiredConditionalIdentities::<T>::mutate(key, |slot| match slot {
                Some((existing_fired_at, count)) => {
                    *existing_fired_at = (*existing_fired_at).min(now);
                    *count = count.saturating_add(1);
                }
                None => {
                    *slot = Some((now, 1));
                }
            });
        }
        PendingConditionalIbeQueue::<T>::insert(index, entry);
        if let Some(ref keeper) = triggered_by {
            Self::pay_conditional_keeper_bounty(index, keeper);
        }
        Self::deposit_event(Event::ConditionalIbeTriggered {
            index,
            triggered_by,
            fired_at: now,
        });
    }

    pub(crate) fn validate_conditional_ibe_envelope(
        who: Option<&T::AccountId>,
        envelope: &IbeEncryptedExtrinsicV1,
        condition: &ConditionalIbeCondition,
        now: u64,
        lifetime_blocks: u32,
        trigger_mode: TriggerMode,
    ) -> Result<Weight, DispatchError> {
        let max_lifetime = match trigger_mode {
            TriggerMode::AutoPoll => MAX_CONDITIONAL_IBE_LIFETIME_BLOCKS,
            TriggerMode::KeeperTriggered { keeper_bounty } => {
                let max_bal: u128 = BalanceOf::<T>::max_value().saturated_into::<u128>();
                ensure!(
                    keeper_bounty <= max_bal,
                    Error::<T>::InvalidConditionalIbeCondition
                );
                MAX_KEEPER_CONDITIONAL_LIFETIME_BLOCKS
            }
        };
        ensure!(
            lifetime_blocks > 0 && lifetime_blocks <= max_lifetime,
            Error::<T>::InvalidConditionalIbeCondition
        );
        ensure!(
            envelope.version == MEV_SHIELD_IBE_VERSION,
            Error::<T>::BadIbeEnvelope
        );
        let min_target_block = now
            .checked_add(IBE_TARGET_LOOKAHEAD_BLOCKS)
            .ok_or(Error::<T>::InvalidConditionalIbeCondition)?;
        let expires_at = now
            .checked_add(u64::from(lifetime_blocks))
            .ok_or(Error::<T>::InvalidConditionalIbeCondition)?;

        if let Some(submitter) = who {
            ensure!(
                !PendingIbeCommitments::<T>::contains_key((submitter, envelope.commitment))
                    && !PendingConditionalIbeCommitments::<T>::contains_key((
                        submitter,
                        envelope.commitment,
                    )),
                Error::<T>::DuplicateIbeCommitment
            );
        }

        ensure!(
            Self::ibe_v2_submission_bootstrap_ready(now),
            Error::<T>::UnknownIbeEpoch
        );

        if let Some(target_block) = condition.fixed_target_block() {
            ensure!(
                target_block >= min_target_block,
                Error::<T>::InvalidConditionalIbeCondition
            );
            ensure!(
                target_block <= expires_at,
                Error::<T>::InvalidConditionalIbeCondition
            );
            ensure!(
                envelope.target_block == target_block,
                Error::<T>::InvalidIbeTargetWindow
            );
            let epoch_key = Self::active_ibe_key_for_target_block(target_block)
                .ok_or(Error::<T>::UnknownIbeEpoch)?;
            ensure!(
                envelope.epoch == epoch_key.epoch,
                Error::<T>::UnknownIbeEpoch
            );
            ensure!(
                epoch_key.key_id == envelope.key_id,
                Error::<T>::WrongIbeEpochKey
            );
            ensure!(
                target_block >= epoch_key.first_block && target_block <= epoch_key.last_block,
                Error::<T>::IbeEpochKeyInactive
            );
            ensure!(
                IbeBlockDecryptionKeys::<T>::get(block_key_storage_key(
                    envelope.epoch,
                    envelope.target_block,
                    envelope.key_id,
                ))
                .is_none(),
                Error::<T>::IbeKeyAlreadyPublished
            );
        } else {
            let not_before_block = envelope.target_block;
            ensure!(
                not_before_block >= min_target_block,
                Error::<T>::InvalidIbeTargetWindow
            );
            ensure!(
                not_before_block <= expires_at,
                Error::<T>::InvalidConditionalIbeCondition
            );
            let epoch_key = Self::active_ibe_key_for_target_block(not_before_block)
                .ok_or(Error::<T>::UnknownIbeEpoch)?;
            ensure!(
                envelope.epoch == epoch_key.epoch,
                Error::<T>::UnknownIbeEpoch
            );
            ensure!(
                epoch_key.key_id == envelope.key_id,
                Error::<T>::WrongIbeEpochKey
            );
            ensure!(
                not_before_block >= epoch_key.first_block
                    && not_before_block <= epoch_key.last_block,
                Error::<T>::IbeEpochKeyInactive
            );
            // Phase-1 validator epoch secret retention horizon check.
            let epoch_len = T::EpochLength::get().max(1);
            let max_retention_block = epoch_key
                .last_block
                .saturating_add(epoch_len.saturating_mul(MAX_CONDITIONAL_RETENTION_EPOCHS));
            ensure!(
                expires_at <= max_retention_block,
                Error::<T>::InvalidConditionalIbeCondition
            );
            let cond_key = conditional_key_storage_key(
                envelope.epoch,
                envelope.key_id,
                not_before_block,
                condition.condition_hash(),
            );
            ensure!(
                !IbeConditionalDecryptionKeys::<T>::contains_key(cond_key)
                    && !ReleasedConditionKeys::<T>::contains_key(cond_key),
                Error::<T>::ConditionKeyAlreadyReleased
            );
        }

        let eval_weight =
            T::ConditionEvaluator::validate_and_weight(who, condition, trigger_mode, now).map_err(
                |err| match err {
                    ConditionValidationError::InvalidCondition => {
                        Error::<T>::InvalidConditionalIbeCondition
                    }
                    ConditionValidationError::UnsupportedCondition => {
                        Error::<T>::UnsupportedCondition
                    }
                },
            )?;

        if trigger_mode == TriggerMode::AutoPoll {
            ensure!(
                ActiveAutoPollWeight::<T>::get()
                    .saturating_add(eval_weight)
                    .ref_time()
                    <= MAX_CONDITIONAL_AUTOPOLL_WEIGHT_PER_BLOCK,
                Error::<T>::AutoPollWeightBudgetExceeded
            );
        }

        Ok(eval_weight)
    }

    pub(crate) fn submit_conditional_encrypted_inner(
        who: T::AccountId,
        encrypted_call: BoundedVec<u8, MaxEncryptedCallSize>,
        condition: ConditionalIbeCondition,
        lifetime_blocks: u32,
        trigger_mode: TriggerMode,
    ) -> DispatchResult {
        match trigger_mode {
            TriggerMode::AutoPoll => {
                let auto_poll_count = PendingConditionalIbeQueue::<T>::count()
                    .saturating_sub(PendingKeeperConditionalCount::<T>::get());
                ensure!(
                    auto_poll_count < MaxPendingExtrinsicsLimit::<T>::get(),
                    Error::<T>::TooManyPendingExtrinsics
                );
            }
            TriggerMode::KeeperTriggered { .. } => {
                ensure!(
                    PendingKeeperConditionalCount::<T>::get() < MAX_KEEPER_CONDITIONAL_ENTRIES,
                    Error::<T>::TooManyKeeperConditionals
                );
            }
        }
        ensure!(
            PendingConditionalIbeBySubmitter::<T>::get(&who) < T::MaxPendingIbePerSender::get(),
            Error::<T>::TooManyPendingIbeForSender
        );
        let envelope = IbeEncryptedExtrinsicV1::decode_v2(encrypted_call.as_slice())
            .map_err(|_| Error::<T>::BadIbeEnvelope)?;
        let now_block: u64 = frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
        let eval_weight = Self::validate_conditional_ibe_envelope(
            Some(&who),
            &envelope,
            &condition,
            now_block,
            lifetime_blocks,
            trigger_mode,
        )?;
        let expires_at = now_block
            .checked_add(u64::from(lifetime_blocks))
            .ok_or(Error::<T>::InvalidConditionalIbeCondition)?;
        let index = NextPendingConditionalIbeIndex::<T>::get();
        let next_index = index
            .checked_add(1)
            .ok_or(Error::<T>::TooManyPendingExtrinsics)?;
        let deposit = Self::ibe_submission_deposit();
        Self::reserve_conditional_ibe_submission_deposit(index, &who, deposit)?;

        if let TriggerMode::KeeperTriggered { keeper_bounty } = trigger_mode {
            let bounty: BalanceOf<T> = keeper_bounty.saturated_into();
            if let Err(err) = Self::reserve_conditional_keeper_bounty(index, &who, bounty) {
                Self::refund_conditional_ibe_submission_deposit(index);
                return Err(err);
            }
        }

        let condition_hash = condition.condition_hash();
        PendingConditionalIbeQueue::<T>::insert(
            index,
            PendingConditionalIbe::<T> {
                who: who.clone(),
                encrypted_call,
                condition,
                condition_hash,
                trigger_mode,
                state: ConditionalEntryState::Pending,
                eval_weight,
                consecutive_eval_errors: 0,
                submitted_at: frame_system::Pallet::<T>::block_number(),
                expires_at,
                epoch: envelope.epoch,
                target_block: envelope.target_block,
                key_id: envelope.key_id,
                commitment: envelope.commitment,
            },
        );
        match trigger_mode {
            TriggerMode::AutoPoll => {
                ActiveConditionalWatchlist::<T>::insert(index, ());
                ActiveAutoPollWeight::<T>::mutate(|w| *w = w.saturating_add(eval_weight));
            }
            TriggerMode::KeeperTriggered { .. } => {
                PendingKeeperConditionalCount::<T>::mutate(|c| *c = c.saturating_add(1));
            }
        }
        NextPendingConditionalIbeIndex::<T>::put(next_index);
        PendingConditionalIbeCommitments::<T>::insert((who.clone(), envelope.commitment), index);
        PendingConditionalIbeBySubmitter::<T>::mutate(&who, |n| *n = n.saturating_add(1));
        Self::deposit_event(Event::ConditionalIbeEncryptedSubmitted {
            index,
            who,
            target_block: envelope.target_block,
            expires_at,
            commitment: envelope.commitment,
        });
        Ok(())
    }

    pub(crate) fn trigger_conditional_inner(caller: T::AccountId, index: u32) -> DispatchResult {
        let entry = PendingConditionalIbeQueue::<T>::get(index)
            .ok_or(Error::<T>::ConditionalEntryNotFound)?;
        ensure!(
            entry.state == ConditionalEntryState::Pending,
            Error::<T>::ConditionalAlreadyFired
        );
        let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
        ensure!(now <= entry.expires_at, Error::<T>::ConditionalIbeExpired);
        ensure!(now >= entry.target_block, Error::<T>::ConditionNotMet);

        let (outcome, _weight) = T::ConditionEvaluator::evaluate(&entry.condition, now);
        match outcome {
            ConditionEvalOutcome::True => {
                Self::mark_conditional_entry_fired(index, entry, now, Some(caller));
                Ok(())
            }
            ConditionEvalOutcome::False => Err(Error::<T>::ConditionNotMet.into()),
            ConditionEvalOutcome::Error => Err(Error::<T>::ConditionEvaluationFailed.into()),
        }
    }

    pub(crate) fn cancel_conditional_inner(who: T::AccountId, index: u32) -> DispatchResult {
        let entry = PendingConditionalIbeQueue::<T>::get(index)
            .ok_or(Error::<T>::ConditionalEntryNotFound)?;
        ensure!(entry.who == who, Error::<T>::NotConditionalSubmitter);
        let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
        ensure!(
            entry.state == ConditionalEntryState::Pending
                && (entry.condition.uses_conditional_identity() || !entry.condition.is_fired(now)),
            Error::<T>::ConditionalAlreadyFired
        );
        let _ = Self::remove_conditional_ibe_entry(index);
        Self::refund_conditional_ibe_submission_deposit(index);
        Self::refund_conditional_keeper_bounty(index);
        Self::deposit_event(Event::ConditionalIbeCancelled { index, who });
        Ok(())
    }

    pub(crate) fn expire_conditional_inner(caller: T::AccountId, index: u32) -> DispatchResult {
        let entry = PendingConditionalIbeQueue::<T>::get(index)
            .ok_or(Error::<T>::ConditionalEntryNotFound)?;
        let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
        let effective_expiry = Self::conditional_entry_effective_expiry(&entry);
        ensure!(now > effective_expiry, Error::<T>::ConditionalNotExpired);
        let _ = Self::remove_conditional_ibe_entry(index);
        Self::refund_conditional_ibe_submission_deposit(index);
        Self::pay_conditional_keeper_bounty(index, &caller);
        Self::deposit_event(Event::ConditionalIbeExpired { index });
        Ok(())
    }

    /// Off-chain helper for keeper bots via `MevShieldIbeApi::triggerable_keeper_conditionals`.
    /// Returns `(triggerable_indices, expirable_indices)` among pending `KeeperTriggered` entries.
    pub fn triggerable_keeper_conditionals(limit: u32) -> (Vec<u32>, Vec<u32>) {
        let max_results = if limit == 0 {
            256usize
        } else {
            usize::try_from(limit).unwrap_or(256)
        };
        let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
        let mut indices: Vec<u32> = PendingConditionalIbeQueue::<T>::iter_keys().collect();
        indices.sort_unstable();

        let mut triggerable = Vec::new();
        let mut expirable = Vec::new();
        for index in indices {
            if triggerable.len().saturating_add(expirable.len()) >= max_results {
                break;
            }
            let Some(entry) = PendingConditionalIbeQueue::<T>::get(index) else {
                continue;
            };
            if !matches!(entry.trigger_mode, TriggerMode::KeeperTriggered { .. })
                || entry.state != ConditionalEntryState::Pending
            {
                continue;
            }
            if now > entry.expires_at {
                expirable.push(index);
                continue;
            }
            if now < entry.target_block {
                continue;
            }
            let (outcome, _) = T::ConditionEvaluator::evaluate(&entry.condition, now);
            if outcome == ConditionEvalOutcome::True {
                triggerable.push(index);
            }
        }
        (triggerable, expirable)
    }

    /// O(1) runtime-enforced no-preemption guard for the conditional queue.
    /// Updated deterministically by `process_conditional_ibe_queue_after` in `on_initialize`.
    pub fn has_fired_conditional_ibe() -> bool {
        HasFiredConditionalIbePending::<T>::get()
    }

    pub fn process_conditional_ibe_queue() -> Weight {
        Self::process_conditional_ibe_queue_after(Weight::zero()).1
    }

    pub(crate) fn process_conditional_ibe_queue_after(base_weight: Weight) -> (Weight, Weight) {
        let mut budget_consumed = Weight::zero();
        let mut reported_consumed = Weight::zero();
        let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into::<u64>();

        let mut indices: Vec<u32> = ActiveConditionalWatchlist::<T>::iter_keys().collect();
        indices.sort_unstable();

        let mut ready_to_decrypt = Vec::<u32>::new();
        let mut pending_autopoll = Vec::<u32>::new();
        let remove_weight = T::DbWeight::get().reads_writes(1, 5);
        let scan_weight = Weight::from_parts(CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME, 0);

        for index in indices {
            if base_weight
                .saturating_add(budget_consumed)
                .saturating_add(scan_weight)
                .ref_time()
                > OnInitializeWeight::<T>::get()
            {
                break;
            }
            budget_consumed = budget_consumed.saturating_add(scan_weight);
            reported_consumed = reported_consumed.saturating_add(scan_weight);

            let Some(entry) = PendingConditionalIbeQueue::<T>::get(index) else {
                ActiveConditionalWatchlist::<T>::remove(index);
                continue;
            };

            let effective_expiry = Self::conditional_entry_effective_expiry(&entry);
            if now > effective_expiry {
                let _ = Self::remove_conditional_ibe_entry(index);
                budget_consumed = budget_consumed.saturating_add(remove_weight);
                reported_consumed = reported_consumed.saturating_add(remove_weight);
                Self::refund_conditional_ibe_submission_deposit(index);
                Self::refund_conditional_keeper_bounty(index);
                Self::deposit_event(Event::ConditionalIbeExpired { index });
                continue;
            }

            let is_ready = match entry.state {
                ConditionalEntryState::Fired { .. } => true,
                ConditionalEntryState::Pending => {
                    !entry.condition.uses_conditional_identity() && entry.condition.is_fired(now)
                }
            };
            if is_ready {
                ready_to_decrypt.push(index);
            } else if entry.trigger_mode == TriggerMode::AutoPoll
                && entry.state == ConditionalEntryState::Pending
                && now >= entry.target_block
            {
                pending_autopoll.push(index);
            }
        }

        // Pass 1: Decrypt and execute already-fired conditional entries in strict FIFO order.
        // Running Pass 1 before Pass 2 ensures an entry that fires during Pass 2 of block `now`
        // (whose threshold key cannot exist until block `now` finalizes) never head-of-line blocks
        // an earlier-fired entry whose decryption key is already available.
        for index in ready_to_decrypt {
            let Some(entry) = PendingConditionalIbeQueue::<T>::get(index) else {
                continue;
            };
            let decrypt_weight = Weight::from_parts(IBE_DECRYPT_WEIGHT_REF_TIME, 0);
            if base_weight
                .saturating_add(budget_consumed)
                .saturating_add(decrypt_weight)
                .ref_time()
                > OnInitializeWeight::<T>::get()
            {
                Self::deposit_event(Event::ExtrinsicPostponed { index });
                break;
            }
            budget_consumed = budget_consumed.saturating_add(decrypt_weight);
            reported_consumed = reported_consumed.saturating_add(decrypt_weight);

            let outcome = if entry.condition.uses_conditional_identity() {
                T::IbeEncryptedTxDecryptor::decrypt_conditional(
                    entry.encrypted_call.as_slice(),
                    entry.condition_hash,
                )
            } else {
                T::IbeEncryptedTxDecryptor::decrypt(entry.encrypted_call.as_slice())
            };

            match outcome {
                IbeDecryptOutcome::NotReady => {
                    Self::deposit_event(Event::IbeBlockKeyUnavailable {
                        index,
                        epoch: entry.epoch,
                        target_block: entry.target_block,
                        key_id: entry.key_id,
                    });
                    Self::deposit_event(Event::ExtrinsicPostponed { index });
                    // Preserve strict FIFO ordering among fired conditional entries.
                    break;
                }
                IbeDecryptOutcome::InvalidAfterKeyAvailable => {
                    let _ = Self::remove_conditional_ibe_entry(index);
                    budget_consumed = budget_consumed.saturating_add(remove_weight);
                    reported_consumed = reported_consumed.saturating_add(remove_weight);
                    Self::forfeit_conditional_ibe_submission_deposit(index);
                    Self::refund_conditional_keeper_bounty(index);
                    Self::deposit_event(Event::ConditionalIbeInvalid { index });
                }
                IbeDecryptOutcome::Ready(inner) => {
                    if !T::DecryptedExtrinsicExecutor::is_authorized_submitter(&entry.who, &inner) {
                        let _ = Self::remove_conditional_ibe_entry(index);
                        budget_consumed = budget_consumed.saturating_add(remove_weight);
                        reported_consumed = reported_consumed.saturating_add(remove_weight);
                        Self::forfeit_conditional_ibe_submission_deposit(index);
                        Self::refund_conditional_keeper_bounty(index);
                        Self::deposit_event(Event::ConditionalIbeInvalid { index });
                        continue;
                    }

                    let Some(info) = T::DecryptedExtrinsicExecutor::dispatch_info(&inner) else {
                        let _ = Self::remove_conditional_ibe_entry(index);
                        budget_consumed = budget_consumed.saturating_add(remove_weight);
                        reported_consumed = reported_consumed.saturating_add(remove_weight);
                        Self::forfeit_conditional_ibe_submission_deposit(index);
                        Self::refund_conditional_keeper_bounty(index);
                        Self::deposit_event(Event::ConditionalIbeInvalid { index });
                        continue;
                    };
                    if info.call_weight.ref_time() > MaxExtrinsicWeight::<T>::get() {
                        let _ = Self::remove_conditional_ibe_entry(index);
                        budget_consumed = budget_consumed.saturating_add(remove_weight);
                        reported_consumed = reported_consumed.saturating_add(remove_weight);
                        Self::forfeit_conditional_ibe_submission_deposit(index);
                        Self::refund_conditional_keeper_bounty(index);
                        Self::deposit_event(Event::ExtrinsicWeightExceeded { index });
                        continue;
                    }

                    let dispatch_weight = T::DbWeight::get()
                        .writes(2)
                        .saturating_add(info.call_weight);
                    if base_weight
                        .saturating_add(budget_consumed)
                        .saturating_add(dispatch_weight)
                        .ref_time()
                        > OnInitializeWeight::<T>::get()
                    {
                        Self::deposit_event(Event::ExtrinsicPostponed { index });
                        break;
                    }

                    // Remove before dispatch (matching regular queue) so inner calls
                    // at `MaxPendingPerSender` / queue cap can self-chain atomically.
                    let _ = Self::remove_conditional_ibe_entry(index);
                    budget_consumed = budget_consumed.saturating_add(remove_weight);
                    reported_consumed = reported_consumed.saturating_add(remove_weight);

                    IbeQueueDrainInProgress::<T>::put(true);
                    let flag_w = T::DbWeight::get().writes(1);
                    budget_consumed = budget_consumed.saturating_add(flag_w);
                    reported_consumed = reported_consumed.saturating_add(flag_w);
                    let applied = T::DecryptedExtrinsicExecutor::apply(inner);
                    IbeQueueDrainInProgress::<T>::kill();
                    budget_consumed = budget_consumed
                        .saturating_add(flag_w)
                        .saturating_add(applied.consumed_weight);
                    reported_consumed = reported_consumed
                        .saturating_add(flag_w)
                        .saturating_add(applied.unaccounted_weight);
                    if applied.success {
                        Self::refund_conditional_ibe_submission_deposit(index);
                    } else {
                        Self::forfeit_conditional_ibe_submission_deposit(index);
                    }
                    Self::refund_conditional_keeper_bounty(index);
                    Self::deposit_event(Event::ConditionalIbeExecuted {
                        index,
                        success: applied.success,
                    });
                }
            }
        }

        // Pass 2: Evaluate `Pending` `AutoPoll` generic conditions whose `not_before_block <= now`.
        for index in pending_autopoll {
            let Some(mut entry) = PendingConditionalIbeQueue::<T>::get(index) else {
                continue;
            };
            if entry.state != ConditionalEntryState::Pending {
                continue;
            }
            if base_weight
                .saturating_add(budget_consumed)
                .saturating_add(entry.eval_weight)
                .ref_time()
                > OnInitializeWeight::<T>::get()
            {
                break;
            }
            let (outcome, actual_eval_weight) =
                T::ConditionEvaluator::evaluate(&entry.condition, now);
            let charged = actual_eval_weight.max(scan_weight);
            budget_consumed = budget_consumed.saturating_add(charged);
            reported_consumed = reported_consumed.saturating_add(charged);

            match outcome {
                ConditionEvalOutcome::False => {
                    if entry.consecutive_eval_errors > 0 {
                        entry.consecutive_eval_errors = 0;
                        PendingConditionalIbeQueue::<T>::insert(index, entry);
                    }
                }
                ConditionEvalOutcome::True => {
                    Self::mark_conditional_entry_fired(index, entry, now, None);
                }
                ConditionEvalOutcome::Error => {
                    entry.consecutive_eval_errors = entry.consecutive_eval_errors.saturating_add(1);
                    if entry.consecutive_eval_errors >= MAX_CONSECUTIVE_CONDITION_EVAL_ERRORS {
                        let _ = Self::remove_conditional_ibe_entry(index);
                        budget_consumed = budget_consumed.saturating_add(remove_weight);
                        reported_consumed = reported_consumed.saturating_add(remove_weight);
                        Self::refund_conditional_ibe_submission_deposit(index);
                        Self::refund_conditional_keeper_bounty(index);
                        Self::deposit_event(Event::ConditionalIbeEvalFailed { index });
                    } else {
                        PendingConditionalIbeQueue::<T>::insert(index, entry);
                    }
                }
            }
        }

        // Cache O(1) preemption status for this block, bounded by
        // `MAX_CONDITIONAL_PREEMPTION_GRACE_BLOCKS` so an entry whose decryption key
        // is permanently missing cannot freeze plaintext traffic indefinitely.
        //
        // For generic conditional entries, preemption starts strictly at `now > fired_at`
        // so block `fired_at` itself can finish and finalize before key release at `fired_at + 1`.
        let has_fired = ActiveConditionalWatchlist::<T>::iter_keys().any(|index| {
            let Some(entry) = PendingConditionalIbeQueue::<T>::get(index) else {
                return false;
            };
            if entry.condition.uses_conditional_identity() {
                match entry.state {
                    ConditionalEntryState::Fired { fired_at } => {
                        now > fired_at
                            && now
                                <= fired_at.saturating_add(MAX_CONDITIONAL_PREEMPTION_GRACE_BLOCKS)
                    }
                    ConditionalEntryState::Pending => false,
                }
            } else {
                now <= entry.expires_at
                    && entry.condition.is_fired(now)
                    && now
                        <= entry
                            .target_block
                            .saturating_add(MAX_CONDITIONAL_PREEMPTION_GRACE_BLOCKS)
            }
        });
        HasFiredConditionalIbePending::<T>::put(has_fired);
        let flag_write = T::DbWeight::get().writes(1);
        (
            budget_consumed.saturating_add(flag_write),
            reported_consumed.saturating_add(flag_write),
        )
    }
}
