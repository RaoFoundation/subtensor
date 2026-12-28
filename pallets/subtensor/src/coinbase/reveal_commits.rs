use super::*;
use ark_serialize::CanonicalDeserialize;
use codec::Decode;
use frame_support::{dispatch, traits::OriginTrait};
use pallet_drand::types::RoundNumber;
use scale_info::prelude::collections::VecDeque;
use subtensor_runtime_common::{MechId, NetUid};
use tle::{
    curves::drand::TinyBLS381,
    stream_ciphers::AESGCMStreamCipherProvider,
    tlock::{TLECiphertext, tld},
};
use w3f_bls::EngineBLS;

/// Contains all necessary information to set weights.
///
/// In the context of commit-reveal v3, this is the payload which should be
/// encrypted, compressed, serialized, and submitted to the `commit_crv3_weights`
/// extrinsic.
#[derive(Encode, Decode)]
#[freeze_struct("b6833b5029be4127")]
pub struct WeightsTlockPayload {
    pub hotkey: Vec<u8>,
    pub uids: Vec<u16>,
    pub values: Vec<u16>,
    pub version_key: u64,
}

/// For the old structure
#[derive(Encode, Decode)]
#[freeze_struct("304e55f41267caa")]
pub struct LegacyWeightsTlockPayload {
    pub uids: Vec<u16>,
    pub values: Vec<u16>,
    pub version_key: u64,
}

type DrandSignature = <TinyBLS381 as EngineBLS>::SignatureGroup;

#[derive(Clone, Copy)]
enum CachedDrandRound {
    Missing,
    InvalidSignature,
    Valid(DrandSignature),
}

/// Per-block in-memory cache of `pallet_drand::Pulses` lookups and decoded BLS signatures.
#[derive(Default)]
pub(super) struct DrandPulseCache {
    last: Option<(RoundNumber, CachedDrandRound)>,
    entries: Vec<(RoundNumber, CachedDrandRound)>,
}

impl DrandPulseCache {
    fn get_or_fetch<T: Config>(&mut self, round_number: RoundNumber) -> CachedDrandRound {
        match self.last {
            Some((last_round, state)) if last_round == round_number => return state,
            None => {
                let fetched = Self::fetch_and_decode::<T>(round_number);
                self.last = Some((round_number, fetched));
                return fetched;
            }
            Some((last_round, last_state)) => {
                if self.entries.is_empty() {
                    self.entries.push((last_round, last_state));
                }
            }
        }
        let state = match self
            .entries
            .binary_search_by_key(&round_number, |(round, _)| *round)
        {
            Ok(idx) => self.entries.get(idx).map_or_else(
                || Self::fetch_and_decode::<T>(round_number),
                |entry| entry.1,
            ),
            Err(idx) => {
                let fetched = Self::fetch_and_decode::<T>(round_number);
                self.entries.insert(idx, (round_number, fetched));
                fetched
            }
        };
        self.last = Some((round_number, state));
        state
    }

    fn fetch_and_decode<T: Config>(round_number: RoundNumber) -> CachedDrandRound {
        let Some(pulse) = pallet_drand::Pulses::<T>::get(round_number) else {
            return CachedDrandRound::Missing;
        };
        let signature_bytes = pulse
            .signature
            .strip_prefix(b"0x")
            .unwrap_or(&pulse.signature);
        let sig_reader = &mut &signature_bytes[..];
        match DrandSignature::deserialize_compressed(sig_reader) {
            Ok(sig) => CachedDrandRound::Valid(sig),
            Err(e) => {
                log::trace!(
                    "Failed to deserialize drand signature for round {round_number}: {e:?}"
                );
                CachedDrandRound::InvalidSignature
            }
        }
    }
}

impl<T: Config> Pallet<T> {
    /// The `reveal_crv3_commits` function is run at the very beginning of epoch `n`,
    pub fn reveal_crv3_commits_for_subnet(netuid: NetUid) -> dispatch::DispatchResult {
        let current_block = Self::get_current_block_as_u64();
        let mut pulse_cache = DrandPulseCache::default();
        Self::reveal_crv3_commits_for_subnet_cached(netuid, current_block, None, &mut pulse_cache)
    }

    pub(super) fn reveal_crv3_commits_for_subnet_cached(
        netuid: NetUid,
        current_block: u64,
        is_due_epoch: Option<bool>,
        pulse_cache: &mut DrandPulseCache,
    ) -> dispatch::DispatchResult {
        let reveal_period = Self::get_reveal_period(netuid);
        // If the subnet is deferred past this block the
        // commits are taken once here and the later block(s) become no-ops.
        let base_epoch = SubnetEpochIndex::<T>::get(netuid);
        // Even with +1 lookahead, cur_epoch cannot reach reveal_period, so reveal_epoch is 0
        // and no commits can be expired or ready to reveal.
        if base_epoch.saturating_add(1) < reveal_period {
            log::trace!("Failed to reveal commit for subnet {netuid} Too early");
            return Ok(());
        }
        let is_due = is_due_epoch.unwrap_or_else(|| Self::should_run_epoch(netuid, current_block));
        let cur_epoch = if is_due {
            base_epoch.saturating_add(1)
        } else {
            base_epoch
        };

        // No commits to reveal until at least epoch reveal_period (reveal_epoch == 0, nothing expired).
        if cur_epoch < reveal_period {
            log::trace!("Failed to reveal commit for subnet {netuid} Too early");
            return Ok(());
        }

        // Weights revealed must have been committed during epoch `cur_epoch - reveal_period`.
        let reveal_epoch = cur_epoch.saturating_sub(reveal_period);

        // All mechanisms share the same epoch, so the reveal_period/reveal_epoch are also the same
        // Reveal for all mechanisms
        for mecid in 0..MechanismCountCurrent::<T>::get(netuid).into() {
            let netuid_index = Self::get_mechanism_storage_index(netuid, mecid.into());

            if reveal_epoch > 0 {
                // Clean expired commits while checking whether `reveal_epoch` exists.
                let mut has_reveal_epoch = false;
                for epoch in TimelockedWeightCommits::<T>::iter_key_prefix(netuid_index) {
                    if epoch < reveal_epoch {
                        TimelockedWeightCommits::<T>::remove(netuid_index, epoch);
                    } else if epoch == reveal_epoch {
                        has_reveal_epoch = true;
                    }
                }
                if !has_reveal_epoch {
                    continue;
                }
            }

            let mut entries = TimelockedWeightCommits::<T>::take(netuid_index, reveal_epoch);
            let mut unrevealed = VecDeque::new();

            // Keep popping items off the front of the queue until we successfully reveal a commit.
            while let Some((who, commit_block, serialized_compresssed_commit, round_number)) =
                entries.pop_front()
            {
                // Try to get the round number from pallet_drand.
                let sig = match pulse_cache.get_or_fetch::<T>(round_number) {
                    CachedDrandRound::Missing => {
                        // Round number used was not found on the chain. Skip this commit.
                        log::trace!(
                            "Failed to reveal commit for mechanism {netuid_index} submitted by {who:?} on block {commit_block} due to missing round number {round_number}; will retry every block in reveal epoch."
                        );
                        unrevealed.push_back((
                            who,
                            commit_block,
                            serialized_compresssed_commit,
                            round_number,
                        ));
                        continue;
                    }
                    CachedDrandRound::Valid(sig) => Some(sig),
                    CachedDrandRound::InvalidSignature => None,
                };

                let reader = &mut &serialized_compresssed_commit[..];
                let commit = match TLECiphertext::<TinyBLS381>::deserialize_compressed(reader) {
                    Ok(c) => c,
                    Err(e) => {
                        log::trace!(
                            "Failed to reveal commit for mechanism {netuid_index} submitted by {who:?} due to error deserializing the commit: {e:?}"
                        );
                        continue;
                    }
                };

                let Some(sig) = sig else {
                    log::trace!(
                        "Failed to reveal commit for mechanism {netuid_index} submitted by {who:?} due to error deserializing signature from drand pallet"
                    );
                    continue;
                };

                if commit.header.v.len() != 32 || commit.header.w.len() != 32 {
                    log::trace!(
                        "Failed to reveal commit for mechanism {netuid_index} submitted by {who:?} due to invalid ciphertext header"
                    );
                    continue;
                }

                let decrypted_bytes: Vec<u8> = match tld::<TinyBLS381, AESGCMStreamCipherProvider>(
                    commit, sig,
                ) {
                    Ok(d) => d,
                    Err(e) => {
                        log::trace!(
                            "Failed to reveal commit for mechanism {netuid_index} submitted by {who:?} due to error decrypting the commit: {e:?}"
                        );
                        continue;
                    }
                };

                // ------------------------------------------------------------------
                // Try to decode payload with the new and legacy formats.
                // ------------------------------------------------------------------
                let (uids, values, version_key) = {
                    let mut reader_new = &decrypted_bytes[..];
                    if let Ok(payload) = WeightsTlockPayload::decode(&mut reader_new) {
                        // Verify hotkey matches committer
                        let mut hk_reader = &payload.hotkey[..];
                        match T::AccountId::decode(&mut hk_reader) {
                            Ok(decoded_hotkey) if decoded_hotkey == who => {
                                (payload.uids, payload.values, payload.version_key)
                            }
                            Ok(_) => {
                                log::trace!(
                                    "Failed to reveal commit for mechanism {netuid_index} submitted by {who:?} due to hotkey mismatch in payload"
                                );
                                continue;
                            }
                            Err(e) => {
                                let mut reader_legacy = &decrypted_bytes[..];
                                match LegacyWeightsTlockPayload::decode(&mut reader_legacy) {
                                    Ok(legacy) => (legacy.uids, legacy.values, legacy.version_key),
                                    Err(_) => {
                                        log::trace!(
                                            "Failed to reveal commit for mechanism {netuid_index} submitted by {who:?} due to error deserializing hotkey: {e:?}"
                                        );
                                        continue;
                                    }
                                }
                            }
                        }
                    } else {
                        // Fallback to legacy payload
                        let mut reader_legacy = &decrypted_bytes[..];
                        match LegacyWeightsTlockPayload::decode(&mut reader_legacy) {
                            Ok(legacy) => (legacy.uids, legacy.values, legacy.version_key),
                            Err(e) => {
                                log::trace!(
                                    "Failed to reveal commit for mechanism {netuid_index} submitted by {who:?} due to error deserializing both payload formats: {e:?}"
                                );
                                continue;
                            }
                        }
                    }
                };

                // ------------------------------------------------------------------
                //                          Apply weights
                // ------------------------------------------------------------------
                if let Err(e) = Self::do_set_mechanism_weights(
                    OriginFor::<T>::signed(who.clone()),
                    netuid,
                    MechId::from(mecid),
                    uids,
                    values,
                    version_key,
                ) {
                    log::trace!(
                        "Failed to `do_set_mechanism_weights` for mechanism {netuid_index} submitted by {who:?}: {e:?}"
                    );
                    continue;
                }

                Self::deposit_event(Event::TimelockedWeightsRevealed(netuid_index, who));
            }

            if !unrevealed.is_empty() {
                TimelockedWeightCommits::<T>::insert(netuid_index, reveal_epoch, unrevealed);
            }
        }

        Ok(())
    }
}
