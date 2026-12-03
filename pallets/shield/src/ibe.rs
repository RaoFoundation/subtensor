use super::*;

impl<T: Config> Pallet<T> {
    /// Install/freeze a finalized NPoS/BABE DKG authority snapshot for `epoch`.
    ///
    /// This is a runtime-internal hook for the PoA -> NPoS transition and
    /// later session/election boundaries. It is deliberately not a
    /// dispatchable extrinsic and it is deliberately not a pallet migration:
    /// the caller must be the runtime transition/session code that already
    /// owns the finalized BABE/NPoS authority and stake snapshot for the
    /// target DKG epoch.
    ///
    /// PR #1708 should call this after BABE/session/staking has initialized
    /// the first post-transition authority set, and then call the same hook
    /// whenever the finalized future N+2 session/election output changes.
    pub fn install_npos_dkg_authority_snapshot_from_transition(
        epoch: u64,
        authorities: Vec<mev_shield_ibe_runtime_api::DkgAuthorityInfo>,
    ) -> DispatchResult {
        ensure!(
            !authorities.is_empty(),
            Error::<T>::BadIbeDkgAuthoritySnapshot
        );

        let mut seen_authorities = sp_std::collections::btree_set::BTreeSet::new();
        let mut total_stake = 0u128;
        for authority in &authorities {
            ensure!(
                authority.consensus_key_kind
                    == mev_shield_ibe_runtime_api::DkgConsensusKeyKind::BabeSr25519,
                Error::<T>::BadIbeDkgAuthoritySnapshot
            );
            ensure!(
                !authority.hotkey_account_id.is_empty() && !authority.authority_id.is_empty(),
                Error::<T>::BadIbeDkgAuthoritySnapshot
            );
            ensure!(authority.stake > 0, Error::<T>::BadIbeDkgAuthoritySnapshot);
            ensure!(
                seen_authorities.insert(authority.authority_id.clone()),
                Error::<T>::BadIbeDkgAuthoritySnapshot
            );
            total_stake = total_stake
                .checked_add(authority.stake)
                .ok_or(Error::<T>::BadIbeDkgAuthoritySnapshot)?;
        }
        ensure!(total_stake > 0, Error::<T>::BadIbeDkgAuthoritySnapshot);
        ensure!(
            !IbeEpochKeys::<T>::contains_key(epoch)
                && !PublishedDkgOutputHashes::<T>::contains_key(epoch),
            Error::<T>::IbeDkgPublicationAlreadyKnown
        );

        IbeNposDkgAuthoritySnapshots::<T>::insert(epoch, authorities.clone());
        IbeDkgAuthoritySnapshots::<T>::insert(epoch, authorities);
        IbeDkgConsensusSources::<T>::insert(
            epoch,
            mev_shield_ibe_runtime_api::DkgConsensusSource::PosBabeRootValidators,
        );
        Ok(())
    }

    pub fn current_ibe_epoch() -> u64 {
        let n: u64 = frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
        let epoch_len = T::EpochLength::get();
        let safe_epoch_len = if epoch_len == 0 { 1 } else { epoch_len };
        n.checked_div(safe_epoch_len).unwrap_or(0)
    }

    /// Base charged weight for v2 submissions before queue-depth premium.
    ///
    /// v2 `submit_encrypted` both validates the IBE envelope and appends to the
    /// runtime queue, so it must not be charged at the cheap v1 event-only
    /// `submit_encrypted` weight.
    pub fn ibe_encrypted_submission_base_weight() -> Weight {
        store_encrypted_weight().saturating_add(T::WeightInfo::submit_encrypted())
    }

    /// Current queue-depth priced weight for a v2 encrypted submission.
    pub fn current_ibe_queue_depth_priced_weight(base: Weight) -> Weight {
        queue_depth_priced_weight(
            base,
            PendingExtrinsics::<T>::count(),
            MaxPendingExtrinsicsLimit::<T>::get(),
        )
        .saturating_add(T::DbWeight::get().reads(2_u64))
    }

    pub fn epoch_bounds(epoch: u64) -> (u64, u64) {
        let len = T::EpochLength::get().max(1);
        let first = epoch.saturating_mul(len);
        let last = first.saturating_add(len.saturating_sub(1));
        (first, last)
    }

    pub fn ensure_epoch_ahead_dkg_snapshots() -> frame_support::weights::Weight {
        let current = Self::current_ibe_epoch();
        let mut reads = 0u64;
        let mut writes = 0u64;

        for offset in 0..=IBE_DKG_EPOCHS_AHEAD {
            let epoch = current.saturating_add(offset);
            reads = reads.saturating_add(4);

            let stored_authorities = IbeDkgAuthoritySnapshots::<T>::get(epoch);
            let stored_source = IbeDkgConsensusSources::<T>::get(epoch);
            let authorities_missing = stored_authorities.is_empty();
            let source_missing = stored_source.is_none();

            // The N+2 snapshot is the handoff point. If it was frozen as PoA
            // before BABE runtime authorities were available, allow exactly that
            // future snapshot to be promoted to PoS before a DKG output exists.
            // Current and N+1 snapshots are left immutable so in-flight DKG
            // plans never drift.
            let may_refresh_future_handoff = offset == IBE_DKG_EPOCHS_AHEAD
                && matches!(
                    stored_source.as_ref(),
                    Some(DkgConsensusSource::PoaAuraRootValidators)
                )
                && !IbeEpochKeys::<T>::contains_key(epoch)
                && !PublishedDkgOutputHashes::<T>::contains_key(epoch);

            if !authorities_missing && !source_missing && !may_refresh_future_handoff {
                continue;
            }

            let provider_authorities = T::IbeDkgAuthorityProvider::authorities_for_epoch(epoch);
            let provider_source = Self::consensus_source_from_authorities(&provider_authorities)
                .unwrap_or_else(|| T::IbeDkgAuthorityProvider::consensus_source_for_epoch(epoch));

            if provider_authorities.is_empty() {
                if may_refresh_future_handoff
                    && matches!(provider_source, DkgConsensusSource::PosBabeRootValidators)
                {
                    // Handoff has begun but the full PoA cohort has not finished
                    // BABE/X25519 transport-key gossip. Remove the stale future PoA plan
                    // and store the PoS source marker so workers retry instead
                    // of producing a key for the wrong consensus authority set.
                    IbeDkgAuthoritySnapshots::<T>::remove(epoch);
                    IbeDkgConsensusSources::<T>::insert(epoch, provider_source);
                    writes = writes.saturating_add(2);
                }
                continue;
            }

            let should_promote_to_pos = may_refresh_future_handoff
                && matches!(provider_source, DkgConsensusSource::PosBabeRootValidators);

            let authorities = if authorities_missing || should_promote_to_pos {
                provider_authorities
            } else {
                stored_authorities
            };
            if authorities.is_empty() {
                continue;
            }

            let source = if source_missing || should_promote_to_pos {
                provider_source
            } else {
                stored_source.unwrap_or_else(|| {
                    T::IbeDkgAuthorityProvider::consensus_source_for_epoch(epoch)
                })
            };

            if authorities_missing || should_promote_to_pos {
                let authority_count = u32::try_from(authorities.len()).unwrap_or(u32::MAX);
                IbeDkgAuthoritySnapshots::<T>::insert(epoch, authorities);
                writes = writes.saturating_add(1);
                Self::deposit_event(Event::IbeDkgAuthoritySnapshotStored {
                    epoch,
                    authority_count,
                });
            }

            if source_missing || should_promote_to_pos {
                IbeDkgConsensusSources::<T>::insert(epoch, source);
                writes = writes.saturating_add(1);
            }
        }

        T::DbWeight::get().reads_writes(reads, writes)
    }

    pub fn dkg_authorities_for_plan(epoch: u64) -> Vec<DkgAuthorityInfo> {
        let snapshot = IbeDkgAuthoritySnapshots::<T>::get(epoch);
        if !snapshot.is_empty() {
            snapshot
        } else {
            T::IbeDkgAuthorityProvider::authorities_for_epoch(epoch)
        }
    }

    pub fn dkg_two_thirds_threshold(total_weight: u128) -> Option<u128> {
        ceil_two_thirds(total_weight).ok()
    }

    pub fn dkg_threshold_atoms_for_active_stake(
        total_stake: u128,
        eligible_stake: u128,
        total_atoms: u128,
    ) -> Option<u128> {
        threshold_atoms_for_active_stake(total_stake, eligible_stake, total_atoms).ok()
    }

    pub fn dkg_authority_is_atom_eligible(
        stake: u128,
        total_stake: u128,
        max_atoms: u32,
    ) -> Option<bool> {
        if stake == 0 || total_stake == 0 || max_atoms == 0 {
            return Some(false);
        }
        Some(
            stake
                .checked_mul(u128::from(max_atoms))?
                .checked_div(total_stake)?
                > 0,
        )
    }

    pub fn expected_dkg_atom_weights(
        authorities: &[DkgAuthorityInfo],
        max_atoms: u32,
    ) -> Option<(u128, u128)> {
        let stakes: Vec<u128> = authorities.iter().map(|a| a.stake).collect();
        expected_dkg_atom_weights(&stakes, max_atoms).ok()
    }

    pub fn dkg_consensus_source_for_plan(epoch: u64) -> DkgConsensusSource {
        IbeDkgConsensusSources::<T>::get(epoch).unwrap_or_else(|| {
            let authorities = IbeDkgAuthoritySnapshots::<T>::get(epoch);
            Self::consensus_source_from_authorities(&authorities)
                .unwrap_or_else(|| T::IbeDkgAuthorityProvider::consensus_source_for_epoch(epoch))
        })
    }

    pub fn dkg_plan_for_epoch(epoch: u64) -> Option<EpochDkgPlan> {
        let authorities = Self::dkg_authorities_for_plan(epoch);
        if authorities.is_empty() {
            return None;
        }
        let (first_block, last_block) = Self::epoch_bounds(epoch);
        Some(EpochDkgPlan {
            epoch,
            first_block,
            last_block,
            consensus_source: Self::dkg_consensus_source_for_plan(epoch),
            max_atoms: T::MaxDkgAtoms::get(),
            authorities,
        })
    }

    pub fn update_latest_published_ibe_epoch(epoch: u64) {
        LatestPublishedIbeEpoch::<T>::mutate(|latest| {
            if latest.is_none_or(|known| epoch > known) {
                *latest = Some(epoch);
            }
        });
    }

    pub fn latest_extendable_ibe_epoch_key(current_epoch: u64) -> Option<IbeEpochPublicKey> {
        // Prefer extending the active epoch key in place (including epoch 0) before
        // falling back to a recently retired epoch key.
        if let Some(key) = IbeEpochKeys::<T>::get(current_epoch) {
            return Some(key);
        }
        let max_lookback = IBE_DKG_EPOCHS_AHEAD.saturating_add(1);
        if let Some(epoch) = LatestPublishedIbeEpoch::<T>::get()
            && epoch <= current_epoch
            && current_epoch.saturating_sub(epoch) <= max_lookback
            && let Some(key) = IbeEpochKeys::<T>::get(epoch)
        {
            return Some(key);
        }
        let mut checked = 0u64;
        let mut epoch = current_epoch;
        while epoch > 0 && checked < max_lookback {
            epoch = epoch.saturating_sub(1);
            checked = checked.saturating_add(1);
            if let Some(key) = IbeEpochKeys::<T>::get(epoch) {
                return Some(key);
            }
        }
        None
    }

    pub fn ibe_epoch_public_key(epoch: u64) -> Option<IbeEpochPublicKey> {
        IbeEpochKeys::<T>::get(epoch)
    }

    /// Return the canonical IBE epoch key clients must use for a target block.
    ///
    /// Emergency DKG fallback extends the latest usable source epoch key in
    /// place. That means clients continue to put the source `epoch` and `key_id`
    /// returned here into the v2 envelope while `first_block..=last_block`
    /// covers the requested target block.
    pub fn active_ibe_key_for_target_block(target_block: u64) -> Option<IbeEpochPublicKey> {
        let epoch_len = T::EpochLength::get().max(1);
        let target_epoch = target_block.checked_div(epoch_len).unwrap_or(0);

        if let Some(epoch_key) = IbeEpochKeys::<T>::get(target_epoch)
            && epoch_key.first_block <= target_block
            && target_block <= epoch_key.last_block
        {
            return Some(epoch_key);
        }

        if let Some(source_epoch) = LatestPublishedIbeEpoch::<T>::get()
            && let Some(epoch_key) = IbeEpochKeys::<T>::get(source_epoch)
            && epoch_key.first_block <= target_block
            && target_block <= epoch_key.last_block
        {
            return Some(epoch_key);
        }

        let max_lookback = IBE_DKG_EPOCHS_AHEAD.saturating_add(1);
        let mut checked = 0u64;
        let mut epoch = target_epoch;
        loop {
            if checked > max_lookback {
                break;
            }
            if let Some(epoch_key) = IbeEpochKeys::<T>::get(epoch)
                && epoch_key.first_block <= target_block
                && target_block <= epoch_key.last_block
            {
                return Some(epoch_key);
            }
            if epoch == 0 {
                break;
            }
            epoch = epoch.saturating_sub(1);
            checked = checked.saturating_add(1);
        }

        None
    }

    /// True when the chain has enough active IBE epoch-key coverage to safely
    /// enable ordinary v2 encrypted submissions at `current_block`.
    ///
    /// The MVP bootstrap contract is intentionally conservative: validators
    /// must have already published/extended active keys for the current block
    /// and for the full B/B+1 inclusion window through B+2.  This avoids a
    /// devnet or PoA->PoS handoff accepting user ciphertext that cannot be
    /// targeted or released because epoch keys are still missing.
    pub fn ibe_v2_submission_bootstrap_ready(current_block: u64) -> bool {
        let mut offset = 0u64;
        while offset <= IBE_TARGET_LOOKAHEAD_BLOCKS {
            let Some(target) = current_block.checked_add(offset) else {
                return false;
            };
            if Self::active_ibe_key_for_target_block(target).is_none() {
                return false;
            }
            offset = offset.saturating_add(1);
        }
        true
    }

    pub fn ensure_ibe_dkg_liveness() -> frame_support::weights::Weight {
        let current = Self::current_ibe_epoch();
        let (_, current_last_block) = Self::epoch_bounds(current);
        let current_block: u64 = frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
        let canonical_submission_target = current_block.saturating_add(IBE_TARGET_LOOKAHEAD_BLOCKS);
        let required_last_block = core::cmp::max(current_last_block, canonical_submission_target);

        // Reads are intentionally conservative: the readiness probes and fallback
        // lookup may inspect current/latest/nearby epoch keys. The important part is
        // that fallback covers the same +2 target the submission gate requires.
        let reads = 4u64;
        let mut writes = 0u64;

        if Self::active_ibe_key_for_target_block(current_block).is_some()
            && Self::active_ibe_key_for_target_block(canonical_submission_target).is_some()
        {
            return T::DbWeight::get().reads_writes(reads, writes);
        }

        if let Some(epoch_key) = IbeEpochKeys::<T>::get(current)
            && epoch_key.last_block >= required_last_block
        {
            return T::DbWeight::get().reads_writes(reads, writes);
        }

        let Some(mut fallback_key) = Self::latest_extendable_ibe_epoch_key(current) else {
            return T::DbWeight::get().reads_writes(reads, writes);
        };

        if fallback_key.last_block >= required_last_block {
            return T::DbWeight::get().reads_writes(reads, writes);
        }

        let source_epoch = fallback_key.epoch;
        let key_id = fallback_key.key_id;
        fallback_key.last_block = required_last_block;
        IbeEpochKeys::<T>::insert(source_epoch, fallback_key);
        Self::update_latest_published_ibe_epoch(source_epoch);
        writes = writes.saturating_add(2);

        let epoch_len = T::EpochLength::get().max(1);
        let extended_epoch = required_last_block
            .checked_div(epoch_len)
            .unwrap_or(current);
        Self::deposit_event(Event::IbeEpochKeyEmergencyExtended {
            source_epoch,
            extended_epoch,
            key_id,
            new_last_block: required_last_block,
        });

        T::DbWeight::get().reads_writes(reads, writes)
    }

    pub fn next_epoch_dkg_plan() -> Option<EpochDkgPlan> {
        let current = Self::current_ibe_epoch();
        let target_epoch = current.saturating_add(IBE_DKG_EPOCHS_AHEAD);
        for epoch in current..=target_epoch {
            if IbeEpochKeys::<T>::contains_key(epoch) {
                continue;
            }
            if let Some(plan) = Self::dkg_plan_for_epoch(epoch) {
                return Some(plan);
            }
        }
        None
    }

    pub fn active_epoch_dkg_plan() -> Option<EpochDkgPlan> {
        Self::dkg_plan_for_epoch(Self::current_ibe_epoch())
    }

    pub(crate) fn genesis_hash_h256() -> sp_core::H256 {
        let genesis = frame_system::Pallet::<T>::block_hash(BlockNumberFor::<T>::zero());
        let bytes = genesis.as_ref();
        if bytes.len() == 32 {
            sp_core::H256::from_slice(bytes)
        } else {
            sp_core::H256::zero()
        }
    }

    pub fn publish_ibe_epoch_public_key_weight(publication: &EpochDkgPublication) -> Weight {
        let atoms = u64::try_from(publication.public_atoms.len()).unwrap_or(u64::MAX);
        let attestations = u64::try_from(publication.attestations.len()).unwrap_or(u64::MAX);
        // Per-atom G2 deserialization + subgroup check (~250 us) and per-attestation
        // sr25519 verification (~100 us), plus storage reads/writes.
        let compute_ref_time = atoms
            .saturating_mul(250_000_000)
            .saturating_add(attestations.saturating_mul(100_000_000));
        let proof_size = u64::try_from(publication.encoded_size()).unwrap_or(u64::MAX);
        T::WeightInfo::set_max_pending_extrinsics_number()
            .saturating_add(T::DbWeight::get().reads_writes(6, 3))
            .saturating_add(Weight::from_parts(compute_ref_time, proof_size))
    }

    pub fn dkg_public_output_hash(publication: &EpochDkgPublication) -> sp_core::H256 {
        mev_shield_ibe_runtime_api::dkg_public_output_hash(
            Self::genesis_hash_h256(),
            publication.epoch,
            publication.key_id,
            publication.first_block,
            publication.last_block,
            publication.consensus_source,
            &publication.master_public_key,
            publication.total_weight,
            publication.threshold_weight,
            &publication.public_atoms,
        )
    }

    pub fn dkg_attestation_payload_hash(
        epoch: u64,
        key_id: [u8; KEY_ID_LEN],
        consensus_source: DkgConsensusSource,
        public_output_hash: sp_core::H256,
        authority_id: &[u8],
        stake: u128,
    ) -> sp_core::H256 {
        mev_shield_ibe_runtime_api::dkg_attestation_payload_hash(
            Self::genesis_hash_h256(),
            epoch,
            key_id,
            consensus_source,
            public_output_hash,
            authority_id,
            stake,
        )
    }

    pub fn verify_epoch_dkg_publication(publication: &EpochDkgPublication) -> DispatchResult {
        Self::verify_epoch_dkg_publication_and_weight(publication).map(|_| ())
    }

    pub(crate) fn verify_epoch_dkg_publication_and_weight(
        publication: &EpochDkgPublication,
    ) -> Result<u128, DispatchError> {
        ensure!(
            !publication.attestations.is_empty()
                && publication.attestations.len()
                    <= usize::try_from(MAX_DKG_AUTHORITIES).unwrap_or(usize::MAX),
            Error::<T>::BadIbeDkgPublication
        );
        ensure!(
            T::IbeKeyVerifier::validate_public_key_point(&publication.master_public_key),
            Error::<T>::BadIbeDkgPublication
        );
        let expected_hash = Self::dkg_public_output_hash(publication);
        ensure!(
            publication.public_output_hash == expected_hash,
            Error::<T>::BadIbeDkgPublication
        );
        let current = Self::current_ibe_epoch();
        ensure!(
            publication.epoch >= current
                && publication.epoch <= current.saturating_add(IBE_DKG_EPOCHS_AHEAD),
            Error::<T>::BadIbeDkgPublication
        );
        let plan =
            Self::dkg_plan_for_epoch(publication.epoch).ok_or(Error::<T>::BadIbeDkgPublication)?;
        ensure!(
            publication.consensus_source == plan.consensus_source,
            Error::<T>::BadIbeDkgPublication
        );
        ensure!(
            publication.first_block == plan.first_block
                && publication.last_block == plan.last_block,
            Error::<T>::BadIbeDkgPublication
        );
        let (expected_total_weight, expected_threshold_weight) =
            Self::expected_dkg_atom_weights(&plan.authorities, plan.max_atoms)
                .ok_or(Error::<T>::BadIbeDkgPublication)?;
        ensure!(
            publication.total_weight == expected_total_weight
                && publication.threshold_weight == expected_threshold_weight,
            Error::<T>::BadIbeDkgPublication
        );
        ensure!(
            publication.total_weight >= publication.threshold_weight
                && publication.threshold_weight > 0,
            Error::<T>::BadIbeDkgPublication
        );
        ensure!(
            publication.public_atoms.len() <= usize::try_from(plan.max_atoms).unwrap_or(usize::MAX),
            Error::<T>::BadIbeDkgPublication
        );
        let mut seen_atoms = sp_std::collections::btree_set::BTreeSet::<u32>::new();
        let mut atom_weight = 0u128;
        for atom in &publication.public_atoms {
            ensure!(atom.share_id > 0, Error::<T>::BadIbeDkgPublication);
            ensure!(atom.weight == 1, Error::<T>::BadIbeDkgPublication);
            ensure!(
                T::IbeKeyVerifier::validate_public_key_point(atom.public_share.as_slice()),
                Error::<T>::BadIbeDkgPublication
            );
            ensure!(
                seen_atoms.insert(atom.share_id),
                Error::<T>::BadIbeDkgPublication
            );
            atom_weight = atom_weight
                .checked_add(atom.weight)
                .ok_or(Error::<T>::BadIbeDkgPublication)?;
        }
        ensure!(
            atom_weight == publication.total_weight,
            Error::<T>::BadIbeDkgPublication
        );
        ensure!(
            !IbeEpochKeys::<T>::contains_key(publication.epoch)
                && !PublishedDkgOutputHashes::<T>::contains_key(publication.epoch),
            Error::<T>::IbeDkgPublicationAlreadyKnown
        );
        let total_stake = plan
            .authorities
            .iter()
            .try_fold(0u128, |acc, a| acc.checked_add(a.stake))
            .ok_or(Error::<T>::BadIbeDkgPublication)?;
        let threshold_stake =
            Self::dkg_two_thirds_threshold(total_stake).ok_or(Error::<T>::BadIbeDkgPublication)?;
        let mut by_authority = sp_std::collections::btree_map::BTreeMap::<Vec<u8>, u128>::new();
        for a in &plan.authorities {
            if Self::dkg_authority_is_atom_eligible(a.stake, total_stake, plan.max_atoms)
                .ok_or(Error::<T>::BadIbeDkgPublication)?
            {
                by_authority.insert(a.authority_id.clone(), a.stake);
            }
        }
        let mut attested_stake = 0u128;
        let mut seen = sp_std::collections::btree_set::BTreeSet::<Vec<u8>>::new();
        for att in &publication.attestations {
            if !seen.insert(att.authority_id.clone()) {
                continue;
            }
            let Some(expected_stake) = by_authority.get(&att.authority_id).copied() else {
                continue;
            };
            if expected_stake != att.stake || att.public_output_hash != expected_hash {
                continue;
            }
            let payload = Self::dkg_attestation_payload_hash(
                publication.epoch,
                publication.key_id,
                publication.consensus_source,
                expected_hash,
                &att.authority_id,
                att.stake,
            );
            if T::IbeDkgAuthorityProvider::verify_authority_signature(
                &att.authority_id,
                payload,
                &att.signature,
            ) {
                attested_stake = attested_stake.saturating_add(att.stake);
            }
        }
        ensure!(
            attested_stake >= threshold_stake,
            Error::<T>::InsufficientIbeDkgAttestationWeight
        );
        Ok(attested_stake)
    }

    pub fn publish_ibe_epoch_public_key_inner(publication: EpochDkgPublication) -> DispatchResult {
        let verified_attested_weight = Self::verify_epoch_dkg_publication_and_weight(&publication)?;
        let master_public_key: BoundedMasterPublicKey = publication
            .master_public_key
            .clone()
            .try_into()
            .map_err(|_| Error::<T>::BadIbeDkgPublication)?;
        let public_atoms: BoundedDkgPublicShareAtoms = publication
            .public_atoms
            .clone()
            .try_into()
            .map_err(|_| Error::<T>::BadIbeDkgPublication)?;
        let epoch_key = IbeEpochPublicKey {
            epoch: publication.epoch,
            key_id: publication.key_id,
            master_public_key,
            total_weight: publication.total_weight,
            threshold_weight: publication.threshold_weight,
            public_atoms,
            first_block: publication.first_block,
            last_block: publication.last_block,
        };
        IbeEpochKeys::<T>::insert(publication.epoch, epoch_key);
        PublishedDkgOutputHashes::<T>::insert(
            publication.epoch,
            Self::dkg_public_output_hash(&publication),
        );
        Self::update_latest_published_ibe_epoch(publication.epoch);
        Self::deposit_event(Event::IbeEpochDkgPublicKeyPublished {
            epoch: publication.epoch,
            key_id: publication.key_id,
            attested_weight: verified_attested_weight,
        });
        Ok(())
    }

    pub(crate) fn enqueue_ibe_encrypted(
        who: T::AccountId,
        encrypted_call: BoundedVec<u8, MaxEncryptedCallSize>,
    ) -> Result<(u32, IbeEncryptedExtrinsicV1), DispatchError> {
        let envelope = IbeEncryptedExtrinsicV1::decode_v2(encrypted_call.as_slice())
            .map_err(|_| Error::<T>::BadIbeEnvelope)?;
        Self::validate_v2_envelope_for_submission(Some(&who), &envelope)?;
        ensure!(
            PendingIbeBySubmitter::<T>::get(&who) < T::MaxPendingIbePerSender::get(),
            Error::<T>::TooManyPendingIbeForSender
        );

        let index = Self::store_pending_encrypted(who.clone(), encrypted_call)?;

        let submission_deposit = Self::ibe_submission_deposit();
        if let Err(error) = Self::reserve_ibe_submission_deposit(index, &who, submission_deposit) {
            Self::rollback_pending_insert(index);
            return Err(error);
        }

        if let Err(error) = Self::after_v2_pending_push(&who, index, &envelope) {
            Self::refund_ibe_submission_deposit(index);
            Self::rollback_pending_insert(index);
            return Err(error);
        }

        Ok((index, envelope))
    }

    pub fn verify_ibe_block_decryption_key_material(key: &IbeBlockDecryptionKeyV1) -> bool {
        if key.version != MEV_SHIELD_IBE_VERSION {
            return false;
        }
        if key.finalized_ordering_block_hash == sp_core::H256::zero() {
            return false;
        }

        let Some(epoch_key) = IbeEpochKeys::<T>::get(key.epoch) else {
            return false;
        };
        if epoch_key.key_id != key.key_id {
            return false;
        }

        let Some(expected_finalized) = key.target_block.checked_sub(1) else {
            return false;
        };
        if key.finalized_ordering_block_number != expected_finalized {
            return false;
        }

        match key.identity_kind {
            IbeIdentityKind::Block => {
                if key.target_block < epoch_key.first_block
                    || key.target_block > epoch_key.last_block
                {
                    return false;
                }
            }
            IbeIdentityKind::Conditional {
                condition_hash,
                not_before_block,
            } => {
                if not_before_block < epoch_key.first_block
                    || not_before_block > epoch_key.last_block
                {
                    return false;
                }
                let epoch_len = T::EpochLength::get().max(1);
                let max_retention_block = epoch_key
                    .last_block
                    .saturating_add(epoch_len.saturating_mul(MAX_CONDITIONAL_RETENTION_EPOCHS))
                    .saturating_add(MAX_CONDITIONAL_PREEMPTION_GRACE_BLOCKS);
                if key.target_block > max_retention_block {
                    return false;
                }
                let cond_key = conditional_key_storage_key(
                    key.epoch,
                    key.key_id,
                    not_before_block,
                    condition_hash,
                );
                let Some((fired_at, count)) = FiredConditionalIdentities::<T>::get(cond_key) else {
                    return false;
                };
                if count == 0 || key.finalized_ordering_block_number < fired_at {
                    return false;
                }
            }
        }

        // Verify the finalized ordering block hash matches canonical on-chain ancestry
        // whenever `frame_system::BlockHash` has recorded that block number.
        let expected_block_num: BlockNumberFor<T> = expected_finalized.saturated_into();
        let onchain_hash = frame_system::Pallet::<T>::block_hash(expected_block_num);
        if onchain_hash != T::Hash::default()
            && onchain_hash.as_ref() != key.finalized_ordering_block_hash.as_bytes()
        {
            return false;
        }

        if !T::IbeKeyVerifier::validate_public_key_point(epoch_key.master_public_key.as_slice()) {
            return false;
        }

        let genesis_hash = frame_system::Pallet::<T>::block_hash(BlockNumberFor::<T>::zero());
        T::IbeKeyVerifier::verify_identity_key(
            genesis_hash,
            &epoch_key,
            key.target_block,
            key.identity_kind,
            key.identity_decryption_key.as_slice(),
        )
    }

    pub fn validate_ibe_block_decryption_key_release(
        key: &IbeBlockDecryptionKeyV1,
    ) -> Result<(), Error<T>> {
        let expected_finalized_ordering_block_number = key
            .target_block
            .checked_sub(1)
            .ok_or(Error::<T>::InvalidIbeFinalityPoint)?;
        ensure!(
            key.finalized_ordering_block_number == expected_finalized_ordering_block_number,
            Error::<T>::InvalidIbeFinalityPoint
        );
        let current_block_u64: u64 =
            frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
        ensure!(
            current_block_u64 >= key.target_block,
            Error::<T>::IbeKeyTooEarly
        );
        ensure!(
            Self::verify_ibe_block_decryption_key_material(key),
            Error::<T>::InvalidIbeBlockDecryptionKey
        );
        ensure!(
            !Self::has_ibe_identity_key(key.epoch, key.target_block, key.key_id, key.identity_kind),
            Error::<T>::IbeKeyAlreadyPublished
        );
        Ok(())
    }

    pub fn store_ibe_block_decryption_key_from_preruntime_digest(
        key: IbeBlockDecryptionKeyV1,
    ) -> Result<bool, Error<T>> {
        if Self::has_ibe_identity_key(key.epoch, key.target_block, key.key_id, key.identity_kind) {
            return Ok(false);
        }
        Self::validate_ibe_block_decryption_key_release(&key)?;
        match key.identity_kind {
            IbeIdentityKind::Block => {
                let storage_key = block_key_storage_key(key.epoch, key.target_block, key.key_id);
                IbeBlockDecryptionKeys::<T>::insert(storage_key, key.clone());
                Self::deposit_event(Event::IbeBlockDecryptionKeySubmitted {
                    epoch: key.epoch,
                    target_block: key.target_block,
                    key_id: key.key_id,
                });
            }
            IbeIdentityKind::Conditional {
                condition_hash,
                not_before_block,
            } => {
                let storage_key = conditional_key_storage_key(
                    key.epoch,
                    key.key_id,
                    not_before_block,
                    condition_hash,
                );
                let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into();
                IbeConditionalDecryptionKeys::<T>::insert(storage_key, key.clone());
                ReleasedConditionKeys::<T>::insert(storage_key, now);
                Self::deposit_event(Event::IbeConditionalDecryptionKeySubmitted {
                    epoch: key.epoch,
                    key_id: key.key_id,
                    not_before_block,
                    condition_hash,
                });
            }
        }
        Ok(true)
    }

    pub fn validate_ibe_block_decryption_key_for_runtime_api(
        key: &IbeBlockDecryptionKeyV1,
    ) -> bool {
        Self::verify_ibe_block_decryption_key_material(key)
    }

    /// Opportunistically prune stale historical block & conditional decryption keys so
    /// key storage does not grow without bound over chain lifetime.
    pub(crate) fn prune_stale_ibe_block_decryption_keys() -> Weight {
        if PendingExtrinsics::<T>::count() > 0 || PendingConditionalIbeQueue::<T>::count() > 0 {
            return T::DbWeight::get().reads(2);
        }
        let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into();
        let cutoff = now.saturating_sub(256);
        if cutoff == 0 {
            return T::DbWeight::get().reads(2);
        }
        let mut stale = Vec::new();
        for key in IbeBlockDecryptionKeys::<T>::iter_keys() {
            if key.1 < cutoff {
                stale.push(key);
                if stale.len() >= 8 {
                    break;
                }
            }
        }
        let mut removed = u64::try_from(stale.len()).unwrap_or(0);
        for key in stale {
            IbeBlockDecryptionKeys::<T>::remove(key);
        }

        let mut stale_cond = Vec::new();
        for (storage_key, value) in IbeConditionalDecryptionKeys::<T>::iter() {
            if value.target_block < cutoff {
                stale_cond.push(storage_key);
                if stale_cond.len() >= 8 {
                    break;
                }
            }
        }
        removed = removed.saturating_add(u64::try_from(stale_cond.len()).unwrap_or(0));
        for key in stale_cond {
            IbeConditionalDecryptionKeys::<T>::remove(key);
        }

        let mut stale_released = Vec::new();
        for storage_key in ReleasedConditionKeys::<T>::iter_keys() {
            // Since new submissions require `not_before_block >= now + 2`, once
            // `not_before_block < cutoff` no future submission can ever reuse this identity.
            if storage_key.2 < cutoff {
                stale_released.push(storage_key);
                if stale_released.len() >= 8 {
                    break;
                }
            }
        }
        removed = removed.saturating_add(u64::try_from(stale_released.len()).unwrap_or(0));
        for key in stale_released {
            ReleasedConditionKeys::<T>::remove(key);
        }

        T::DbWeight::get().reads_writes(2u64.saturating_add(removed), removed)
    }

    /// Import self-verifying threshold-IBE block decryption keys from pre-runtime digests.
    ///
    /// Each combined key is ~160 bytes and verified in a single BLS12-381 pairing check
    /// against the epoch master public key, avoiding oversized raw share blobs in headers.
    pub(crate) fn ingest_ibe_block_key_preruntime_digests() -> Weight {
        let mut imported = 0u64;
        let mut attempted = 0u64;
        let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into();

        for log_item in frame_system::Pallet::<T>::digest().logs().iter() {
            let sp_runtime::DigestItem::PreRuntime(engine_id, payload) = log_item else {
                continue;
            };

            if engine_id != &IBE_BLOCK_DECRYPTION_KEYS_ENGINE_ID {
                continue;
            }

            let Ok(data) = codec::DecodeAll::decode_all(&mut &payload[..])
                .map(|d: IbeBlockDecryptionKeyPreRuntimeDigestData| d)
            else {
                log::debug!(target: LOG_TARGET, "ignoring malformed IBE block-key pre-runtime digest");
                continue;
            };

            for key in data.keys {
                if key.target_block > now {
                    continue;
                }
                attempted = attempted.saturating_add(1);
                match Self::store_ibe_block_decryption_key_from_preruntime_digest(key) {
                    Ok(true) => imported = imported.saturating_add(1),
                    Ok(false) => {}
                    Err(error) => {
                        log::debug!(
                            target: LOG_TARGET,
                            "ignoring invalid IBE block-key pre-runtime key: {:?}",
                            error,
                        );
                    }
                }
            }
        }

        T::DbWeight::get()
            .reads_writes(1u64.saturating_add(attempted.saturating_mul(3)), imported)
            .saturating_add(Weight::from_parts(
                attempted.saturating_mul(IBE_PAIRING_VERIFY_WEIGHT_REF_TIME),
                0,
            ))
    }

    pub(crate) fn process_pending_ibe_extrinsic(
        index: u32,
        pending: PendingExtrinsic<T>,
        total_budget_so_far: Weight,
        mut budget_weight: Weight,
        mut reported_weight: Weight,
        remove_weight: Weight,
    ) -> PendingProcess {
        let decrypt_weight = Weight::from_parts(IBE_DECRYPT_WEIGHT_REF_TIME, 0);
        if total_budget_so_far
            .saturating_add(decrypt_weight)
            .ref_time()
            > OnInitializeWeight::<T>::get()
        {
            Self::deposit_event(Event::ExtrinsicPostponed { index });
            return PendingProcess::Break(budget_weight, reported_weight);
        }
        budget_weight = budget_weight.saturating_add(decrypt_weight);
        reported_weight = reported_weight.saturating_add(decrypt_weight);

        let outcome = T::IbeEncryptedTxDecryptor::decrypt(pending.encrypted_call.as_slice());
        let inner = match outcome {
            IbeDecryptOutcome::NotReady => {
                // Keep the entry at the FIFO head. A missing or not-yet-imported
                // block key must not let a block author consume/drop encrypted
                // work and then execute plaintext non-operational calls.
                if let Some(meta) = PendingIbeMetadata::<T>::get(index) {
                    let r = T::DbWeight::get().reads(1);
                    budget_weight = budget_weight.saturating_add(r);
                    reported_weight = reported_weight.saturating_add(r);
                    Self::deposit_event(Event::IbeBlockKeyUnavailable {
                        index,
                        epoch: meta.epoch,
                        target_block: meta.target_block,
                        key_id: meta.key_id,
                    });
                }
                Self::deposit_event(Event::ExtrinsicPostponed { index });
                return PendingProcess::Break(budget_weight, reported_weight);
            }
            IbeDecryptOutcome::InvalidAfterKeyAvailable => {
                Self::forfeit_ibe_submission_deposit(index);
                Self::remove_pending_index(index);
                budget_weight = budget_weight.saturating_add(remove_weight);
                reported_weight = reported_weight.saturating_add(remove_weight);
                Self::deposit_event(Event::IbeEncryptedExtrinsicInvalid { index });
                return PendingProcess::Continue(budget_weight, reported_weight);
            }
            IbeDecryptOutcome::Ready(inner) => inner,
        };

        if !T::DecryptedExtrinsicExecutor::is_authorized_submitter(&pending.who, &inner) {
            Self::forfeit_ibe_submission_deposit(index);
            Self::remove_pending_index(index);
            budget_weight = budget_weight.saturating_add(remove_weight);
            reported_weight = reported_weight.saturating_add(remove_weight);
            Self::deposit_event(Event::IbeEncryptedExtrinsicInvalid { index });
            return PendingProcess::Continue(budget_weight, reported_weight);
        }

        let Some(info) = T::DecryptedExtrinsicExecutor::dispatch_info(&inner) else {
            Self::forfeit_ibe_submission_deposit(index);
            Self::remove_pending_index(index);
            budget_weight = budget_weight.saturating_add(remove_weight);
            reported_weight = reported_weight.saturating_add(remove_weight);
            Self::deposit_event(Event::IbeEncryptedExtrinsicInvalid { index });
            return PendingProcess::Continue(budget_weight, reported_weight);
        };

        let dispatch_weight = T::DbWeight::get()
            .writes(2)
            .saturating_add(info.call_weight);
        // MaxExtrinsicWeight is a ref_time-only storage limit. Do not compare
        // against Weight::from_parts(limit, 0), because that creates a zero
        // proof-size ceiling and rejects ordinary calls with non-zero proof_size.
        if info.call_weight.ref_time() > MaxExtrinsicWeight::<T>::get() {
            Self::forfeit_ibe_submission_deposit(index);
            Self::remove_pending_index(index);
            budget_weight = budget_weight.saturating_add(remove_weight);
            reported_weight = reported_weight.saturating_add(remove_weight);
            Self::deposit_event(Event::ExtrinsicWeightExceeded { index });
            Self::deposit_event(Event::IbeEncryptedExtrinsicExecuted {
                index,
                success: false,
            });
            return PendingProcess::Continue(budget_weight, reported_weight);
        }

        // OnInitializeWeight is also stored as a ref_time-only budget.
        if total_budget_so_far
            .saturating_add(decrypt_weight)
            .saturating_add(dispatch_weight)
            .ref_time()
            > OnInitializeWeight::<T>::get()
        {
            Self::deposit_event(Event::ExtrinsicPostponed { index });
            return PendingProcess::Break(budget_weight, reported_weight);
        }

        Self::remove_pending_index(index);
        budget_weight = budget_weight.saturating_add(remove_weight);
        reported_weight = reported_weight.saturating_add(remove_weight);

        IbeQueueDrainInProgress::<T>::put(true);
        let flag_w = T::DbWeight::get().writes(1);
        budget_weight = budget_weight.saturating_add(flag_w);
        reported_weight = reported_weight.saturating_add(flag_w);
        let applied = T::DecryptedExtrinsicExecutor::apply(inner);

        IbeQueueDrainInProgress::<T>::kill();
        budget_weight = budget_weight
            .saturating_add(flag_w)
            .saturating_add(applied.consumed_weight);
        reported_weight = reported_weight
            .saturating_add(flag_w)
            .saturating_add(applied.unaccounted_weight);
        if applied.success {
            Self::refund_ibe_submission_deposit(index);
        } else {
            Self::forfeit_ibe_submission_deposit(index);
        }
        Self::deposit_event(Event::IbeEncryptedExtrinsicExecuted {
            index,
            success: applied.success,
        });
        PendingProcess::Continue(budget_weight, reported_weight)
    }

    pub fn ibe_block_decryption_key(
        epoch: u64,
        target_block: u64,
        key_id: [u8; KEY_ID_LEN],
    ) -> Option<IbeBlockDecryptionKeyV1> {
        IbeBlockDecryptionKeys::<T>::get(block_key_storage_key(epoch, target_block, key_id))
    }

    pub fn ibe_conditional_decryption_key(
        epoch: u64,
        key_id: [u8; KEY_ID_LEN],
        not_before_block: u64,
        condition_hash: sp_core::H256,
    ) -> Option<IbeBlockDecryptionKeyV1> {
        IbeConditionalDecryptionKeys::<T>::get(conditional_key_storage_key(
            epoch,
            key_id,
            not_before_block,
            condition_hash,
        ))
    }

    pub fn has_ibe_identity_key(
        epoch: u64,
        target_block: u64,
        key_id: [u8; KEY_ID_LEN],
        identity_kind: IbeIdentityKind,
    ) -> bool {
        match identity_kind {
            IbeIdentityKind::Block => Self::has_ibe_block_key(epoch, target_block, key_id),
            IbeIdentityKind::Conditional {
                condition_hash,
                not_before_block,
            } => Self::ibe_conditional_decryption_key(
                epoch,
                key_id,
                not_before_block,
                condition_hash,
            )
            .is_some(),
        }
    }

    pub fn pending_ibe_identities(limit: u32) -> Vec<IbePendingIdentity> {
        let limit_usize = if limit == 0 {
            usize::MAX
        } else {
            usize::try_from(limit).unwrap_or(usize::MAX)
        };
        let next_index = NextPendingExtrinsicIndex::<T>::get();
        let count: u32 = PendingExtrinsics::<T>::count();
        let start_index = Self::pending_queue_start_index(next_index, count);
        let mut identities = sp_std::collections::btree_map::BTreeMap::<
            (u64, u64, [u8; KEY_ID_LEN], IbeIdentityKind),
            (u32, u32),
        >::new();

        for index in start_index..next_index {
            if identities.len() >= limit_usize {
                break;
            }
            let Some(meta) = PendingIbeMetadata::<T>::get(index) else {
                continue;
            };
            let key = (
                meta.epoch,
                meta.target_block,
                meta.key_id,
                IbeIdentityKind::Block,
            );
            identities
                .entry(key)
                .and_modify(|range| {
                    range.0 = range.0.min(index);
                    range.1 = range.1.max(index);
                })
                .or_insert((index, index));
        }

        // Section 8 `AtBlock` conditional entries use the standard block-identity key
        // release path. Iterate in deterministic numeric index order and expose `AtBlock`
        // entries at `now + 1` so finality at `target_block - 1` unlocks keys in time.
        let now: u64 = frame_system::Pallet::<T>::block_number().saturated_into::<u64>();
        let next_block = now.saturating_add(1);
        let mut cond_indices: Vec<u32> = PendingConditionalIbeQueue::<T>::iter_keys().collect();
        cond_indices.sort_unstable();
        for index in cond_indices {
            if identities.len() >= limit_usize {
                break;
            }
            let Some(entry) = PendingConditionalIbeQueue::<T>::get(index) else {
                continue;
            };
            if entry.condition.uses_conditional_identity() {
                continue;
            }
            if now > entry.expires_at
                || !(entry.condition.is_fired(now) || entry.condition.is_fired(next_block))
            {
                continue;
            }
            let key = (
                entry.epoch,
                entry.target_block,
                entry.key_id,
                IbeIdentityKind::Block,
            );
            identities
                .entry(key)
                .and_modify(|range| {
                    range.0 = range.0.min(index);
                    range.1 = range.1.max(index);
                })
                .or_insert((index, index));
        }

        // Generic fired conditional identities (EvmStaticCall / StorageCompare / Combinator):
        // O(fired_groups) discovery via `FiredConditionalIdentities`. Each identity unlocks
        // for `target_block = fired_at + 1` once block `fired_at` finalizes.
        let mut fired_entries: Vec<_> = FiredConditionalIdentities::<T>::iter().collect();
        fired_entries.sort_by_key(|((epoch, key_id, not_before, hash), (fired_at, _))| {
            (*fired_at, *epoch, *not_before, *key_id, *hash)
        });
        for ((epoch, key_id, not_before_block, condition_hash), (fired_at, count)) in fired_entries
        {
            if identities.len() >= limit_usize {
                break;
            }
            if count == 0 {
                continue;
            }
            let storage_key =
                conditional_key_storage_key(epoch, key_id, not_before_block, condition_hash);
            if IbeConditionalDecryptionKeys::<T>::contains_key(storage_key) {
                continue;
            }
            let identity_kind = IbeIdentityKind::Conditional {
                condition_hash,
                not_before_block,
            };
            let target_block = fired_at.saturating_add(1);
            identities
                .entry((epoch, target_block, key_id, identity_kind))
                .or_insert((0, count.saturating_sub(1)));
        }

        identities
            .into_iter()
            .map(
                |(
                    (epoch, target_block, key_id, identity_kind),
                    (first_queue_index, last_queue_index),
                )| IbePendingIdentity {
                    epoch,
                    target_block,
                    key_id,
                    identity_kind,
                    first_queue_index,
                    last_queue_index,
                },
            )
            .collect()
    }

    /// Whether the runtime is currently applying decrypted threshold-IBE queue entries.
    pub fn is_ibe_queue_drain_in_progress() -> bool {
        IbeQueueDrainInProgress::<T>::get()
    }

    /// O(1) runtime-enforced no-preemption guard for the regular threshold-IBE queue.
    pub fn has_due_ibe_queue_head() -> bool {
        HasDueIbeQueueHeadPending::<T>::get()
    }

    /// Same as `has_due_ibe_queue_head`, evaluated explicitly against queue state at `block_number`.
    pub fn has_due_ibe_queue_head_at(block_number: u64) -> bool {
        Self::due_ibe_queue_head_at(block_number).is_some()
    }

    /// Return the earliest due threshold-IBE queue entry at `block_number` ordered by
    /// `(target_block, queue_index)`. Scanning past future-target entries (`target > block_number`)
    /// ensures a `B+2` entry inserted ahead of a `B+1` entry cannot hide a due entry or
    /// defeat the no-preemption guard.
    pub fn due_ibe_queue_head_at(block_number: u64) -> Option<IbePendingIdentity> {
        let next_index = NextPendingExtrinsicIndex::<T>::get();
        let count: u32 = PendingExtrinsics::<T>::count();
        if count == 0 {
            return None;
        }

        let start_index = Self::pending_queue_start_index(next_index, count);
        let mut best: Option<(u64, u32, PendingIbeMeta<T>)> = None;
        for index in start_index..next_index {
            if !PendingExtrinsics::<T>::contains_key(index) {
                continue;
            }

            let Some(meta) = PendingIbeMetadata::<T>::get(index) else {
                continue;
            };

            if meta.target_block > block_number {
                continue;
            }

            let replace = match &best {
                None => true,
                Some((best_target, best_idx, _)) => {
                    (meta.target_block, index) < (*best_target, *best_idx)
                }
            };
            if replace {
                best = Some((meta.target_block, index, meta));
            }
        }

        best.map(|(_, index, meta)| IbePendingIdentity {
            epoch: meta.epoch,
            target_block: meta.target_block,
            key_id: meta.key_id,
            identity_kind: IbeIdentityKind::Block,
            first_queue_index: index,
            last_queue_index: index,
        })
    }

    pub fn has_ibe_block_key(epoch: u64, target_block: u64, key_id: [u8; KEY_ID_LEN]) -> bool {
        Self::ibe_block_decryption_key(epoch, target_block, key_id).is_some()
    }
}
