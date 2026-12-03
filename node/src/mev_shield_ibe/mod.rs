pub mod block_import;
pub mod crypto;
pub mod dkg;
pub mod finality;
pub mod network;
pub mod preruntime_digest;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use codec::{Decode, Encode};
use futures::{StreamExt, channel::mpsc};
use parking_lot::Mutex;
use sp_core::H256;
use stp_mev_shield_ibe::{
    IbeBlockDecryptionKeyV1, IbeEpochPublicKey, IbeIdentityKind, IbePartialDecryptionKeyShareV1,
    IbePendingIdentity,
};

use self::{
    crypto::{combine_identity_key, derive_partial_identity_key, verify_partial_identity_key},
    dkg::{DkgKeySource, IdentityRoundKey},
    network::WireMessage,
};

#[derive(Clone)]
pub struct SharePoolConfig {
    pub max_pending_identities: u32,
}

#[subtensor_macros::freeze_struct("a4ca93f9fd48ada9")]
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Debug, Encode, Decode)]
pub struct IdentityRound {
    pub epoch: u64,
    pub target_block: u64,
    pub key_id: [u8; 16],
    pub identity_kind: IbeIdentityKind,
}

impl From<&IbePendingIdentity> for IdentityRound {
    fn from(identity: &IbePendingIdentity) -> Self {
        Self {
            epoch: identity.epoch,
            target_block: identity.target_block,
            key_id: identity.key_id,
            identity_kind: identity.identity_kind,
        }
    }
}

impl From<&IdentityRound> for IdentityRoundKey {
    fn from(round: &IdentityRound) -> Self {
        Self {
            epoch: round.epoch,
            target_block: round.target_block,
            key_id: round.key_id,
        }
    }
}

#[derive(Default)]
struct RoundState {
    shares: BTreeMap<u32, IbePartialDecryptionKeyShareV1>,
    local_shares: Vec<IbePartialDecryptionKeyShareV1>,
    combined_key: Option<IbeBlockDecryptionKeyV1>,
}

#[derive(Clone)]
pub struct MevShieldIbeSharePool {
    inner: Arc<Inner>,
}

struct Inner {
    cfg: SharePoolConfig,
    dkg: Arc<dyn DkgKeySource>,
    genesis_hash: H256,

    rounds: Mutex<BTreeMap<IdentityRound, RoundState>>,

    /// Identities whose encrypted ordering predecessor has finalized, mapped to their
    /// canonical `(ordering_block_number, ordering_block_hash)`. Shares are accepted
    /// only for unlocked rounds whose hash matches the canonical ordering block hash.
    finalized_unlocked: Mutex<BTreeMap<IdentityRound, (u64, H256)>>,

    outbound: mpsc::UnboundedSender<WireMessage>,
}

impl MevShieldIbeSharePool {
    pub fn new(
        cfg: SharePoolConfig,
        dkg: Arc<dyn DkgKeySource>,
    ) -> Result<
        (
            Self,
            mpsc::UnboundedReceiver<WireMessage>,
            mpsc::UnboundedSender<WireMessage>,
        ),
        String,
    > {
        dkg.refresh()?;

        let genesis_hash = dkg.genesis_hash();

        let (out_tx, out_rx) = mpsc::unbounded();
        let (in_tx, in_rx) = mpsc::unbounded();

        let pool = Self {
            inner: Arc::new(Inner {
                cfg,
                dkg,
                genesis_hash,
                rounds: Mutex::new(BTreeMap::new()),
                finalized_unlocked: Mutex::new(BTreeMap::new()),
                outbound: out_tx,
            }),
        };

        pool.spawn_inbound(in_rx);

        Ok((pool, out_rx, in_tx))
    }

    pub fn cache_runtime_epoch_public_key(&self, epoch_key: IbeEpochPublicKey) {
        self.inner.dkg.cache_runtime_epoch_public_key(epoch_key);
    }

    /// Prune finalized/drained rounds so `rounds` and `finalized_unlocked` never fill up
    /// and deadlock decryption after `max_pending_identities` shielded blocks.
    pub fn prune_finalized_rounds(
        &self,
        finalized_block_number: u64,
        still_pending: &BTreeSet<IdentityRound>,
    ) {
        let retain_after = finalized_block_number.saturating_sub(16);
        let mut unlocked = self.inner.finalized_unlocked.lock();
        let mut rounds = self.inner.rounds.lock();
        unlocked
            .retain(|round, _| still_pending.contains(round) || round.target_block >= retain_after);
        rounds
            .retain(|round, _| still_pending.contains(round) || round.target_block >= retain_after);
    }

    fn spawn_inbound(&self, inbound: mpsc::UnboundedReceiver<WireMessage>) {
        let pool = self.clone();

        if let Err(error) = std::thread::Builder::new()
            .name("mev-shield-ibe-inbound".into())
            .spawn(move || {
                futures::executor::block_on(async move {
                    let mut inbound = inbound;
                    while let Some(msg) = inbound.next().await {
                        match msg {
                            WireMessage::PartialDecryptionKeyShareV1(share) => {
                                pool.import_share(share);
                            }
                            WireMessage::DkgDealerCommitmentV1(_)
                            | WireMessage::DkgAcceptanceVoteV1(_)
                            | WireMessage::DkgOutputAttestationV1(_)
                            | WireMessage::DkgTransportKeyV1(_) => {}
                        }
                    }
                });
            })
        {
            log::warn!("failed to spawn MeV Shield IBE inbound share pool: {error}");
        }
    }

    pub fn mark_finalized_identity_unlocked(
        &self,
        identity: IbePendingIdentity,
        finalized_ordering_block_number: u64,
        finalized_ordering_block_hash: H256,
        current_best_block: u64,
    ) {
        let Some(expected_finalized_ordering_block_number) = identity.target_block.checked_sub(1)
        else {
            return;
        };
        if finalized_ordering_block_number != expected_finalized_ordering_block_number {
            return;
        }
        if current_best_block < expected_finalized_ordering_block_number {
            return;
        }
        if finalized_ordering_block_hash == H256::zero() {
            return;
        }

        let round = IdentityRound::from(&identity);
        let dkg_round = IdentityRoundKey::from(&round);

        // Allow authorities without a local secret bundle (0-atom or newly elected)
        // to unlock the round and assemble peers' shares whenever public output is known.
        if self
            .inner
            .dkg
            .public_output_for_identity(&dkg_round)
            .is_none()
        {
            return;
        }

        self.inner.finalized_unlocked.lock().insert(
            round.clone(),
            (
                finalized_ordering_block_number,
                finalized_ordering_block_hash,
            ),
        );

        self.publish_local_shares(
            round,
            finalized_ordering_block_number,
            finalized_ordering_block_hash,
        );
    }

    fn publish_local_shares(
        &self,
        round: IdentityRound,
        finalized_ordering_block_number: u64,
        finalized_ordering_block_hash: H256,
    ) {
        // Reuse cached local partial shares instead of re-deriving BLS scalar muls every 6s,
        // and skip re-broadcasting if the combined key is already ready.
        {
            let rounds = self.inner.rounds.lock();
            if let Some(state) = rounds.get(&round) {
                if state.combined_key.is_some() {
                    return;
                }
                if !state.local_shares.is_empty() {
                    for share in &state.local_shares {
                        let _ = self.inner.outbound.unbounded_send(
                            WireMessage::PartialDecryptionKeyShareV1(share.clone()),
                        );
                    }
                    return;
                }
            }
        }

        let dkg_round = IdentityRoundKey::from(&round);

        let Some(bundle) = self.inner.dkg.secret_bundle_for_identity(&dkg_round) else {
            return;
        };

        let epoch_key = bundle.epoch_key();

        if epoch_key.epoch != round.epoch || epoch_key.key_id != round.key_id {
            return;
        }

        let mut derived = Vec::with_capacity(bundle.local_atoms.len());
        for atom in &bundle.local_atoms {
            let Ok(share) = derive_partial_identity_key(
                self.inner.genesis_hash,
                &bundle,
                round.target_block,
                round.identity_kind,
                atom,
                finalized_ordering_block_number,
                finalized_ordering_block_hash,
            ) else {
                continue;
            };

            self.import_share(share.clone());
            derived.push(share.clone());

            let _ = self
                .inner
                .outbound
                .unbounded_send(WireMessage::PartialDecryptionKeyShareV1(share));
        }

        if !derived.is_empty() {
            let mut rounds = self.inner.rounds.lock();
            if let Some(state) = rounds.get_mut(&round) {
                state.local_shares = derived;
            }
        }
    }

    pub fn import_share(&self, share: IbePartialDecryptionKeyShareV1) -> bool {
        let round = IdentityRound {
            epoch: share.epoch,
            target_block: share.target_block,
            key_id: share.key_id,
            identity_kind: share.identity_kind,
        };

        // Premature remote threshold-IBE shares are rejected, not cached.
        // The share must match the exact canonical finalized ordering block number & hash.
        let Some(expected_finalized_ordering_block_number) = share.target_block.checked_sub(1)
        else {
            return false;
        };
        if share.finalized_ordering_block_number != expected_finalized_ordering_block_number {
            return false;
        }
        let Some((unlocked_number, unlocked_hash)) =
            self.inner.finalized_unlocked.lock().get(&round).copied()
        else {
            return false;
        };
        if share.finalized_ordering_block_number != unlocked_number
            || share.finalized_ordering_block_hash != unlocked_hash
        {
            return false;
        }

        // Fast-path dedup before expensive BLS12-381 pairing verification: never overwrite
        // an already-verified share or accept redundant shares for an already-combined round.
        {
            let rounds = self.inner.rounds.lock();
            let Ok(max_pending_identities) = usize::try_from(self.inner.cfg.max_pending_identities)
            else {
                return false;
            };
            if let Some(state) = rounds.get(&round) {
                if state.combined_key.is_some() || state.shares.contains_key(&share.share_id) {
                    return false;
                }
            } else if rounds.len() >= max_pending_identities {
                return false;
            }
        }

        let dkg_round = IdentityRoundKey::from(&round);

        let Some(public_atom) = self
            .inner
            .dkg
            .public_atom_for_identity(&dkg_round, share.share_id)
        else {
            return false;
        };

        if !verify_partial_identity_key(self.inner.genesis_hash, &public_atom, &share) {
            return false;
        }

        let mut rounds = self.inner.rounds.lock();
        let Ok(max_pending_identities) = usize::try_from(self.inner.cfg.max_pending_identities)
        else {
            return false;
        };
        if !rounds.contains_key(&round) && rounds.len() >= max_pending_identities {
            return false;
        }
        let state = rounds.entry(round).or_default();
        if state.shares.contains_key(&share.share_id) {
            return false;
        }

        state.shares.insert(share.share_id, share);
        true
    }

    pub fn try_combine_ready_keys(&self) -> Vec<IbeBlockDecryptionKeyV1> {
        let mut out = Vec::new();
        let finalized_unlocked_snapshot = self.inner.finalized_unlocked.lock().clone();
        let mut rounds = self.inner.rounds.lock();
        for (round, state) in rounds.iter_mut() {
            let Some((_, expected_ordering_hash)) = finalized_unlocked_snapshot.get(round).copied()
            else {
                continue;
            };
            if let Some(key) = state.combined_key.as_ref() {
                out.push(key.clone());
                continue;
            }

            let dkg_round = IdentityRoundKey::from(round);

            let Some(public_output) = self.inner.dkg.public_output_for_identity(&dkg_round) else {
                continue;
            };

            let shares: Vec<_> = state.shares.values().cloned().collect();

            let Ok(combined) = combine_identity_key(
                self.inner.genesis_hash,
                &public_output,
                round.target_block,
                round.identity_kind,
                Some(expected_ordering_hash),
                &shares,
            ) else {
                continue;
            };

            state.combined_key = Some(combined.clone());
            out.push(combined);
        }

        out
    }

    pub fn max_pending_identities(&self) -> u32 {
        self.inner.cfg.max_pending_identities
    }
}

pub mod dkg_weighting;

pub mod dkg_protocol;

pub mod dkg_worker;

pub mod dkg_runtime_keys;

pub mod dkg_submitter;
pub mod outbound_fanout;

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]
mod share_pool_hardening_tests {
    use super::*;
    use crate::mev_shield_ibe::{
        dkg::{DkgOutputSink, ProductionDkgKeySource},
        dkg_protocol::{
            DkgRoundId, LocalDkgKeys, build_dealer_commitment, dealer_commitment_payload_hash,
            decrypt_share, finalize_local_output, plan_from_runtime_authorities,
            verify_plain_share,
        },
    };
    use codec::Encode;
    use mev_shield_ibe_runtime_api::DkgConsensusSource;
    use rand_core::OsRng;
    use sp_core::{Pair, crypto::ByteArray, sr25519};
    use stp_mev_shield_ibe::{
        BoundedIbeBlockDecryptionKeys, IbeBlockDecryptionKeyPreRuntimeDigestData,
        IbeBlockDecryptionKeyV1, KEY_ID_LEN, MAX_IBE_BLOCK_KEYS_PER_DIGEST, MEV_SHIELD_IBE_VERSION,
    };
    use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};

    fn make_two_validator_bundles(
        genesis_hash: H256,
    ) -> (
        crypto::EpochSecretShareBundle,
        crypto::EpochSecretShareBundle,
    ) {
        let p1 = sr25519::Pair::from_seed(&[1u8; 32]);
        let p2 = sr25519::Pair::from_seed(&[2u8; 32]);
        let a1 = p1.public().to_raw_vec();
        let a2 = p2.public().to_raw_vec();
        let s1 = StaticSecret::from([11u8; 32]);
        let s2 = StaticSecret::from([22u8; 32]);
        let pk1 = X25519PublicKey::from(&s1).to_bytes();
        let pk2 = X25519PublicKey::from(&s2).to_bytes();

        let atom_plan =
            plan_from_runtime_authorities(vec![(a1.clone(), 50, pk1), (a2.clone(), 50, pk2)], 4)
                .unwrap();
        let threshold_atoms = usize::try_from(atom_plan.threshold_weight).unwrap();
        let round = DkgRoundId {
            epoch: 1,
            key_id: [9u8; KEY_ID_LEN],
            first_block: 10,
            last_block: 1000,
            genesis_hash,
        };
        let k1 = LocalDkgKeys {
            authority_id: a1.clone(),
            authority_ids: vec![a1.clone()],
            x25519_secret: s1,
            x25519_public: pk1,
        };
        let k2 = LocalDkgKeys {
            authority_id: a2.clone(),
            authority_ids: vec![a2.clone()],
            x25519_secret: s2,
            x25519_public: pk2,
        };
        let mut c1 =
            build_dealer_commitment(&mut OsRng, round.clone(), &k1, 50, &atom_plan, Vec::new())
                .unwrap();
        c1.authority_signature = p1
            .sign(dealer_commitment_payload_hash(&c1).as_fixed_bytes())
            .to_raw_vec();
        let mut c2 =
            build_dealer_commitment(&mut OsRng, round.clone(), &k2, 50, &atom_plan, Vec::new())
                .unwrap();
        c2.authority_signature = p2
            .sign(dealer_commitment_payload_hash(&c2).as_fixed_bytes())
            .to_raw_vec();
        let dealers = vec![c1.clone(), c2.clone()];

        let collect_verified =
            |recipient: &LocalDkgKeys| -> Vec<dkg_protocol::VerifiedDealerShare> {
                let mut out = Vec::new();
                for (sender_pk, c) in [(pk1, &c1), (pk2, &c2)] {
                    for enc in c
                        .encrypted_shares
                        .iter()
                        .filter(|s| s.recipient_authority_id == recipient.authority_id)
                    {
                        let plain = decrypt_share(&recipient.x25519_secret, sender_pk, &round, enc)
                            .unwrap();
                        verify_plain_share(c, &plain, threshold_atoms).unwrap();
                        let scalar =
                            dkg_protocol::scalar_from_bytes_for_worker(&plain.secret_scalar)
                                .unwrap();
                        out.push(dkg_protocol::VerifiedDealerShare {
                            dealer_authority_id: plain.dealer_authority_id,
                            share_id: plain.share_id,
                            scalar,
                        });
                    }
                }
                out
            };

        let b1 = finalize_local_output(
            &round,
            DkgConsensusSource::PosBabeRootValidators,
            &atom_plan,
            &a1,
            &dealers,
            &collect_verified(&k1),
        )
        .unwrap();
        let b2 = finalize_local_output(
            &round,
            DkgConsensusSource::PosBabeRootValidators,
            &atom_plan,
            &a2,
            &dealers,
            &collect_verified(&k2),
        )
        .unwrap();
        (b1, b2)
    }

    #[test]
    fn share_pool_prunes_old_rounds_and_rejects_wrong_ordering_hash() {
        let genesis = H256::repeat_byte(0xAA);
        let (b1, b2) = make_two_validator_bundles(genesis);
        let key_id = b1.public.epoch_key.key_id;

        let dir =
            std::env::temp_dir().join(format!("mev-shield-pool-prune-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dkg = Arc::new(ProductionDkgKeySource::new(genesis, &dir).unwrap());
        dkg.upsert_public_output(b1.public.clone()).unwrap();
        dkg.upsert_secret_bundle(b1.clone()).unwrap();

        let (pool, _out_rx, _in_tx) = MevShieldIbeSharePool::new(
            SharePoolConfig {
                max_pending_identities: 4,
            },
            dkg,
        )
        .unwrap();

        // Fill and prune well beyond `max_pending_identities = 4` (25 rounds).
        for target_block in 20u64..45u64 {
            let ordering_hash = H256::from_low_u64_be(target_block);
            let identity = IbePendingIdentity {
                epoch: 1,
                target_block,
                key_id,
                identity_kind: IbeIdentityKind::Block,
                first_queue_index: 0,
                last_queue_index: 0,
            };
            pool.mark_finalized_identity_unlocked(
                identity,
                target_block - 1,
                ordering_hash,
                target_block,
            );

            // Wrong ordering hash must be rejected.
            let bad_share = derive_partial_identity_key(
                genesis,
                &b2,
                target_block,
                IbeIdentityKind::Block,
                &b2.local_atoms[0],
                target_block - 1,
                H256::repeat_byte(0xFF),
            )
            .unwrap();
            assert!(!pool.import_share(bad_share));

            // Matching ordering hash shares from b2 are accepted and never overwritten.
            for atom in &b2.local_atoms {
                let share = derive_partial_identity_key(
                    genesis,
                    &b2,
                    target_block,
                    IbeIdentityKind::Block,
                    atom,
                    target_block - 1,
                    ordering_hash,
                )
                .unwrap();
                assert!(pool.import_share(share.clone()));
                // Duplicate share must be rejected (no overwrite).
                assert!(!pool.import_share(share));
            }

            let ready = pool.try_combine_ready_keys();
            assert!(
                ready.iter().any(|k| k.target_block == target_block),
                "target block {target_block} must combine after pruning old rounds",
            );

            // Prune as finality advances.
            pool.prune_finalized_rounds(target_block + 20, &BTreeSet::new());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_atom_proposer_unlocks_and_combines_using_cached_runtime_epoch_key() {
        let genesis = H256::repeat_byte(0xBB);
        let (b1, b2) = make_two_validator_bundles(genesis);
        let key_id = b1.public.epoch_key.key_id;

        let dir =
            std::env::temp_dir().join(format!("mev-shield-zero-atom-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // Empty local DKG directory (no secret bundle at all!).
        let dkg = Arc::new(ProductionDkgKeySource::new(genesis, &dir).unwrap());

        let (pool, _out_rx, _in_tx) = MevShieldIbeSharePool::new(
            SharePoolConfig {
                max_pending_identities: 16,
            },
            dkg,
        )
        .unwrap();
        // Cache only the on-chain public epoch key.
        pool.cache_runtime_epoch_public_key(b1.public.epoch_key.clone());

        let target_block = 50u64;
        let ordering_hash = H256::repeat_byte(0x55);
        pool.mark_finalized_identity_unlocked(
            IbePendingIdentity {
                epoch: 1,
                target_block,
                key_id,
                identity_kind: IbeIdentityKind::Block,
                first_queue_index: 0,
                last_queue_index: 0,
            },
            target_block - 1,
            ordering_hash,
            target_block,
        );

        for bundle in [&b1, &b2] {
            for atom in &bundle.local_atoms {
                let share = derive_partial_identity_key(
                    genesis,
                    bundle,
                    target_block,
                    IbeIdentityKind::Block,
                    atom,
                    target_block - 1,
                    ordering_hash,
                )
                .unwrap();
                assert!(pool.import_share(share));
            }
        }

        let combined = pool.try_combine_ready_keys();
        assert_eq!(combined.len(), 1);
        assert_eq!(combined[0].target_block, target_block);
        assert_eq!(combined[0].finalized_ordering_block_hash, ordering_hash);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn conditional_identity_round_derives_combines_and_separates_from_block_identity() {
        let genesis = H256::repeat_byte(0xCC);
        let (b1, b2) = make_two_validator_bundles(genesis);
        let key_id = b1.public.epoch_key.key_id;

        let dir = std::env::temp_dir().join(format!(
            "mev-shield-conditional-round-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let dkg = Arc::new(ProductionDkgKeySource::new(genesis, &dir).unwrap());
        dkg.upsert_public_output(b1.public.clone()).unwrap();
        dkg.upsert_secret_bundle(b1.clone()).unwrap();

        let (pool, _out_rx, _in_tx) = MevShieldIbeSharePool::new(
            SharePoolConfig {
                max_pending_identities: 16,
            },
            dkg,
        )
        .unwrap();

        let cond_kind = IbeIdentityKind::Conditional {
            condition_hash: H256::repeat_byte(0x77),
            not_before_block: 15,
        };
        let target_block = 40u64;
        let ordering_hash = H256::repeat_byte(0x40);

        pool.mark_finalized_identity_unlocked(
            IbePendingIdentity {
                epoch: 1,
                target_block,
                key_id,
                identity_kind: cond_kind,
                first_queue_index: 0,
                last_queue_index: 0,
            },
            target_block - 1,
            ordering_hash,
            target_block,
        );
        pool.mark_finalized_identity_unlocked(
            IbePendingIdentity {
                epoch: 1,
                target_block,
                key_id,
                identity_kind: IbeIdentityKind::Block,
                first_queue_index: 0,
                last_queue_index: 0,
            },
            target_block - 1,
            ordering_hash,
            target_block,
        );

        for atom in &b2.local_atoms {
            let cond_share = derive_partial_identity_key(
                genesis,
                &b2,
                target_block,
                cond_kind,
                atom,
                target_block - 1,
                ordering_hash,
            )
            .unwrap();
            assert!(pool.import_share(cond_share));

            let block_share = derive_partial_identity_key(
                genesis,
                &b2,
                target_block,
                IbeIdentityKind::Block,
                atom,
                target_block - 1,
                ordering_hash,
            )
            .unwrap();
            assert!(pool.import_share(block_share));
        }

        let ready = pool.try_combine_ready_keys();
        let cond_key = ready
            .iter()
            .find(|k| k.identity_kind == cond_kind)
            .expect("conditional identity key combined");
        let block_key = ready
            .iter()
            .find(|k| k.identity_kind == IbeIdentityKind::Block)
            .expect("block identity key combined");
        assert_ne!(
            cond_key.identity_decryption_key, block_key.identity_decryption_key,
            "conditional and block IBE identities must produce distinct decryption keys"
        );
        assert!(crypto::verify_identity_key(
            genesis,
            &b1.public.epoch_key,
            target_block,
            cond_kind,
            &cond_key.identity_decryption_key
        ));
        assert!(!crypto::verify_identity_key(
            genesis,
            &b1.public.epoch_key,
            target_block,
            IbeIdentityKind::Block,
            &cond_key.identity_decryption_key
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn max_combined_key_preruntime_digest_fits_well_under_128_kib() {
        let mut keys = Vec::new();
        for i in 0..MAX_IBE_BLOCK_KEYS_PER_DIGEST {
            keys.push(IbeBlockDecryptionKeyV1 {
                version: MEV_SHIELD_IBE_VERSION,
                epoch: 1,
                target_block: 100 + u64::from(i),
                key_id: [1u8; KEY_ID_LEN],
                identity_kind: IbeIdentityKind::Block,
                finalized_ordering_block_number: 99 + u64::from(i),
                finalized_ordering_block_hash: H256::repeat_byte(i as u8),
                identity_decryption_key: vec![0xAAu8; 48].try_into().unwrap(),
            });
        }
        let digest = IbeBlockDecryptionKeyPreRuntimeDigestData {
            keys: BoundedIbeBlockDecryptionKeys::try_from(keys).unwrap(),
        };
        let encoded = digest.encode();
        // 32 combined keys should be ~3.6 KiB, orders of magnitude under the 128 KiB limit.
        assert!(
            encoded.len() < 8 * 1024,
            "unexpectedly large combined-key digest: {} bytes",
            encoded.len()
        );
    }
}
