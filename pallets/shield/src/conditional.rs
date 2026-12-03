use super::*;

impl<T: Config> Pallet<T> {
    pub fn conditional_encrypted_submission_weight(
        condition: &ConditionalIbeCondition,
        lifetime_blocks: u32,
    ) -> Weight {
        Self::conditional_encrypted_submission_weight_for_len(0, condition, lifetime_blocks)
    }

    pub fn conditional_encrypted_submission_weight_for_len(
        ciphertext_len: usize,
        condition: &ConditionalIbeCondition,
        lifetime_blocks: u32,
    ) -> Weight {
        let lifetime = u64::from(lifetime_blocks);
        let db_read_per_block = T::DbWeight::get().reads(1);
        let eval_weight = Weight::from_parts(condition.condition_eval_weight_ref_time(), 0)
            .saturating_add(db_read_per_block)
            .saturating_mul(lifetime);
        let stored_entry_bytes = u64::try_from(ciphertext_len)
            .unwrap_or(u64::MAX)
            .saturating_add(condition.encoded_condition_len())
            .saturating_add(128);
        let storage_rent_ref_time = stored_entry_bytes
            .saturating_mul(lifetime)
            .saturating_mul(CONDITIONAL_IBE_STORAGE_RENT_WEIGHT_PER_BYTE_BLOCK);
        let committee_premium_ref_time =
            CONDITIONAL_IBE_COMMITTEE_PREMIUM_WEIGHT_REF_TIME.saturating_mul(lifetime);
        let variable_weight = eval_weight.saturating_add(Weight::from_parts(
            storage_rent_ref_time.saturating_add(committee_premium_ref_time),
            stored_entry_bytes.saturating_mul(lifetime),
        ));
        let base = queue_depth_priced_weight(
            Self::ibe_encrypted_submission_base_weight(),
            PendingConditionalIbeQueue::<T>::count(),
            MaxPendingExtrinsicsLimit::<T>::get(),
        )
        .saturating_add(T::DbWeight::get().reads(2));
        base.saturating_add(variable_weight)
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

    pub(crate) fn remove_conditional_ibe_entry(index: u32) -> Option<PendingConditionalIbe<T>> {
        let entry = PendingConditionalIbeQueue::<T>::take(index)?;
        PendingConditionalIbeCommitments::<T>::remove((&entry.who, entry.commitment));
        let remaining = PendingConditionalIbeBySubmitter::<T>::get(&entry.who).saturating_sub(1);
        if remaining == 0 {
            PendingConditionalIbeBySubmitter::<T>::remove(&entry.who);
        } else {
            PendingConditionalIbeBySubmitter::<T>::insert(&entry.who, remaining);
        }
        Some(entry)
    }

    pub(crate) fn validate_conditional_ibe_envelope(
        who: Option<&T::AccountId>,
        envelope: &IbeEncryptedExtrinsicV1,
        condition: &ConditionalIbeCondition,
        now: u64,
        lifetime_blocks: u32,
    ) -> DispatchResult {
        ensure!(
            lifetime_blocks > 0 && lifetime_blocks <= MAX_CONDITIONAL_IBE_LIFETIME_BLOCKS,
            Error::<T>::InvalidConditionalIbeCondition
        );
        ensure!(
            envelope.version == MEV_SHIELD_IBE_VERSION,
            Error::<T>::BadIbeEnvelope
        );
        let target_block = condition.target_block();
        let min_target_block = now
            .checked_add(IBE_TARGET_LOOKAHEAD_BLOCKS)
            .ok_or(Error::<T>::InvalidConditionalIbeCondition)?;
        ensure!(
            target_block >= min_target_block,
            Error::<T>::InvalidConditionalIbeCondition
        );
        let expires_at = now
            .checked_add(u64::from(lifetime_blocks))
            .ok_or(Error::<T>::InvalidConditionalIbeCondition)?;
        ensure!(
            target_block <= expires_at,
            Error::<T>::InvalidConditionalIbeCondition
        );
        ensure!(
            envelope.target_block == target_block,
            Error::<T>::InvalidIbeTargetWindow
        );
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
        Ok(())
    }

    pub(crate) fn submit_conditional_encrypted_inner(
        who: T::AccountId,
        encrypted_call: BoundedVec<u8, MaxEncryptedCallSize>,
        condition: ConditionalIbeCondition,
        lifetime_blocks: u32,
    ) -> DispatchResult {
        ensure!(
            PendingConditionalIbeQueue::<T>::count() < MaxPendingExtrinsicsLimit::<T>::get(),
            Error::<T>::TooManyPendingExtrinsics
        );
        ensure!(
            PendingConditionalIbeBySubmitter::<T>::get(&who) < T::MaxPendingIbePerSender::get(),
            Error::<T>::TooManyPendingIbeForSender
        );
        let envelope = IbeEncryptedExtrinsicV1::decode_v2(encrypted_call.as_slice())
            .map_err(|_| Error::<T>::BadIbeEnvelope)?;
        let now_block: u64 = frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
        Self::validate_conditional_ibe_envelope(
            Some(&who),
            &envelope,
            &condition,
            now_block,
            lifetime_blocks,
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
        PendingConditionalIbeQueue::<T>::insert(
            index,
            PendingConditionalIbe::<T> {
                who: who.clone(),
                encrypted_call,
                condition,
                submitted_at: frame_system::Pallet::<T>::block_number(),
                expires_at,
                epoch: envelope.epoch,
                target_block: envelope.target_block,
                key_id: envelope.key_id,
                commitment: envelope.commitment,
            },
        );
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
        let mut indices: Vec<u32> = PendingConditionalIbeQueue::<T>::iter_keys().collect();
        indices.sort_unstable();

        for index in indices {
            let eval_weight = Weight::from_parts(CONDITIONAL_IBE_EVAL_WEIGHT_REF_TIME, 0);
            if base_weight
                .saturating_add(budget_consumed)
                .saturating_add(eval_weight)
                .ref_time()
                > OnInitializeWeight::<T>::get()
            {
                break;
            }
            budget_consumed = budget_consumed.saturating_add(eval_weight);
            reported_consumed = reported_consumed.saturating_add(eval_weight);

            let Some(entry) = PendingConditionalIbeQueue::<T>::get(index) else {
                continue;
            };
            let remove_weight = T::DbWeight::get().reads_writes(1, 3);
            if now > entry.expires_at {
                let _ = Self::remove_conditional_ibe_entry(index);
                budget_consumed = budget_consumed.saturating_add(remove_weight);
                reported_consumed = reported_consumed.saturating_add(remove_weight);
                Self::refund_conditional_ibe_submission_deposit(index);
                Self::deposit_event(Event::ConditionalIbeExpired { index });
                continue;
            }
            if !entry.condition.is_fired(now) {
                continue;
            }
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

            match T::IbeEncryptedTxDecryptor::decrypt(entry.encrypted_call.as_slice()) {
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
                    Self::deposit_event(Event::ConditionalIbeInvalid { index });
                }
                IbeDecryptOutcome::Ready(inner) => {
                    if !T::DecryptedExtrinsicExecutor::is_authorized_submitter(&entry.who, &inner) {
                        let _ = Self::remove_conditional_ibe_entry(index);
                        budget_consumed = budget_consumed.saturating_add(remove_weight);
                        reported_consumed = reported_consumed.saturating_add(remove_weight);
                        Self::forfeit_conditional_ibe_submission_deposit(index);
                        Self::deposit_event(Event::ConditionalIbeInvalid { index });
                        continue;
                    }

                    let Some(info) = T::DecryptedExtrinsicExecutor::dispatch_info(&inner) else {
                        let _ = Self::remove_conditional_ibe_entry(index);
                        budget_consumed = budget_consumed.saturating_add(remove_weight);
                        reported_consumed = reported_consumed.saturating_add(remove_weight);
                        Self::forfeit_conditional_ibe_submission_deposit(index);
                        Self::deposit_event(Event::ConditionalIbeInvalid { index });
                        continue;
                    };
                    if info.call_weight.ref_time() > MaxExtrinsicWeight::<T>::get() {
                        let _ = Self::remove_conditional_ibe_entry(index);
                        budget_consumed = budget_consumed.saturating_add(remove_weight);
                        reported_consumed = reported_consumed.saturating_add(remove_weight);
                        Self::forfeit_conditional_ibe_submission_deposit(index);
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
                    Self::deposit_event(Event::ConditionalIbeExecuted {
                        index,
                        success: applied.success,
                    });
                }
            }
        }

        // Cache O(1) preemption status for this block, bounded by
        // `MAX_CONDITIONAL_PREEMPTION_GRACE_BLOCKS` so an entry whose decryption key
        // is permanently missing cannot freeze plaintext traffic for 5,000 blocks.
        let has_fired = PendingConditionalIbeQueue::<T>::iter().any(|(_, entry)| {
            now <= entry.expires_at
                && entry.condition.is_fired(now)
                && now
                    <= entry
                        .target_block
                        .saturating_add(MAX_CONDITIONAL_PREEMPTION_GRACE_BLOCKS)
        });
        HasFiredConditionalIbePending::<T>::put(has_fired);
        let flag_write = T::DbWeight::get().writes(1);
        (
            budget_consumed.saturating_add(flag_write),
            reported_consumed.saturating_add(flag_write),
        )
    }
}
