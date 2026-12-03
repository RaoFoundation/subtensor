//! Local unsigned submission of finalized epoch DKG public outputs.

use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

use codec::Encode;
use mev_shield_ibe_runtime_api::{EpochDkgPublication, MevShieldIbeApi};
use node_subtensor_runtime::{
    RuntimeCall, UncheckedExtrinsic,
    opaque::{Block, UncheckedExtrinsic as OpaqueExtrinsic},
};
use sc_client_api::HeaderBackend;
use sc_service::SpawnTaskHandle;
use sc_transaction_pool::TransactionPoolHandle;
use sc_transaction_pool_api::{TransactionPool, TransactionSource};
use sp_api::ProvideRuntimeApi;
use sp_runtime::OpaqueExtrinsic as SpOpaqueExtrinsic;

use crate::client::FullClient;

const MAX_PENDING_PUBLICATIONS: usize = 16;
const MAX_SUBMISSION_ATTEMPTS: u32 = 32;

struct QueuedPublication {
    publication: EpochDkgPublication,
    attempts: u32,
    next_retry_at: Instant,
}

fn build_unsigned_publish_epoch_key_extrinsic(
    publication: EpochDkgPublication,
) -> Option<OpaqueExtrinsic> {
    let call =
        RuntimeCall::MevShield(pallet_shield::Call::publish_ibe_epoch_public_key { publication });
    let unchecked = UncheckedExtrinsic::new_bare(call);
    SpOpaqueExtrinsic::from_bytes(&unchecked.encode()).ok()
}

fn publication_attestation_weight(publication: &EpochDkgPublication) -> u128 {
    publication
        .attestations
        .iter()
        .fold(0u128, |acc, att| acc.saturating_add(att.stake))
}

fn queue_epoch_publication(
    pending_publications: &mut VecDeque<QueuedPublication>,
    publication: EpochDkgPublication,
) {
    let new_weight = publication_attestation_weight(&publication);
    let mut already_have_at_least_as_good = false;
    pending_publications.retain(|queued| {
        let same_key = queued.publication.epoch == publication.epoch
            && queued.publication.key_id == publication.key_id;
        if !same_key {
            return true;
        }
        let queued_weight = publication_attestation_weight(&queued.publication);
        if queued_weight >= new_weight {
            already_have_at_least_as_good = true;
            true
        } else {
            false
        }
    });
    if !already_have_at_least_as_good {
        while pending_publications.len() >= MAX_PENDING_PUBLICATIONS {
            pending_publications.pop_front();
        }
        pending_publications.push_back(QueuedPublication {
            publication,
            attempts: 0,
            next_retry_at: Instant::now(),
        });
    }
}

pub fn spawn_dkg_publication_submitter(
    spawn: &SpawnTaskHandle,
    client: Arc<FullClient>,
    transaction_pool: Arc<TransactionPoolHandle<Block, FullClient>>,
    mut rx: futures::channel::mpsc::UnboundedReceiver<EpochDkgPublication>,
) {
    use futures::StreamExt;

    spawn.spawn(
        "mev-shield-ibe-dkg-publication-submitter",
        None,
        Box::pin(async move {
            let mut pending_publications: VecDeque<QueuedPublication> = VecDeque::new();
            loop {
                tokio::select! {
                    publication = rx.next() => {
                        let Some(publication) = publication else { break; };
                        queue_epoch_publication(&mut pending_publications, publication);
                    },
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {},
                }

                let now = Instant::now();
                let count = pending_publications.len();
                for _ in 0..count {
                    let Some(mut item) = pending_publications.pop_front() else {
                        break;
                    };
                    if item.next_retry_at > now {
                        pending_publications.push_back(item);
                        continue;
                    }
                    let at_hash = client.info().best_hash;
                    // Drop immediately if the epoch key is already published on-chain.
                    if matches!(
                        client
                            .runtime_api()
                            .ibe_epoch_public_key(at_hash, item.publication.epoch),
                        Ok(Some(_))
                    ) {
                        continue;
                    }
                    let Some(xt) =
                        build_unsigned_publish_epoch_key_extrinsic(item.publication.clone())
                    else {
                        continue;
                    };
                    if let Err(err) = transaction_pool
                        .submit_one(at_hash, TransactionSource::Local, xt)
                        .await
                    {
                        item.attempts = item.attempts.saturating_add(1);
                        if item.attempts < MAX_SUBMISSION_ATTEMPTS {
                            let backoff_ms = 500u64.saturating_mul(1u64 << item.attempts.min(5));
                            item.next_retry_at = Instant::now()
                                .checked_add(Duration::from_millis(backoff_ms))
                                .unwrap_or_else(Instant::now);
                            log::debug!(
                                target: "mev-shield-ibe",
                                "failed to submit local epoch {} DKG publication (attempt {}); retrying: {err:?}",
                                item.publication.epoch,
                                item.attempts,
                            );
                            pending_publications.push_back(item);
                        } else {
                            log::warn!(
                                target: "mev-shield-ibe",
                                "dropping epoch {} DKG publication after {} failed attempts: {err:?}",
                                item.publication.epoch,
                                item.attempts,
                            );
                        }
                    }
                }
            }
        }),
    );
}
