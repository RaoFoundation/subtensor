// This file is part of Substrate.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: GPL-3.0-or-later WITH Classpath-exception-2.0

// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.

// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
// GNU General Public License for more details.

// You should have received a copy of the GNU General Public License
// along with this program. If not, see <https://www.gnu.org/licenses/>.

use codec::{Decode, DecodeAll, Encode};
use finality_grandpa::voter_set::VoterSet;
use log::debug;
use parking_lot::Mutex;
use std::{
	collections::{HashMap, HashSet},
	marker::PhantomData,
	sync::Arc,
};

use sc_client_api::{backend::Backend, utils::is_descendent_of};
use sc_consensus::{
	shared_data::{SharedDataLocked, SharedDataLockedUpgradable},
	BlockCheckParams, BlockImport, BlockImportParams, ImportResult, JustificationImport,
};
use sc_telemetry::TelemetryHandle;
use sc_utils::mpsc::TracingUnboundedSender;
use sp_api::{ApiExt, Core, RuntimeApiInfo};
use sp_blockchain::BlockStatus;
use sp_consensus::{BlockOrigin, Error as ConsensusError, SelectChain};
use sp_consensus_grandpa::{
	AuthorityList, ConsensusLog, GrandpaApi, PqGrandpaConsensusApi, ScheduledChange, SetId,
	GRANDPA_ENGINE_ID,
};
use sp_runtime::{
	generic::OpaqueDigestItemId,
	traits::{Block as BlockT, Header as HeaderT, NumberFor, Zero},
	Justification,
};

use crate::{
	authorities::{AuthoritySet, DelayKind, PendingChange, SharedAuthoritySet},
	environment,
	justification::GrandpaJustification,
	notification::GrandpaJustificationSender,
	AuthoritySetChanges, ClientForGrandpa, CommandOrError, Error, NewAuthoritySet, VoterCommand,
	LOG_TARGET,
};

/// A block-import handler for GRANDPA.
///
/// This scans each imported block for signals of changing authority set.
/// If the block being imported enacts an authority set change then:
/// - If the current authority set is still live: we import the block
/// - Otherwise, the block must include a valid justification.
///
/// When using GRANDPA, the block import worker should be using this block import
/// object.
pub struct GrandpaBlockImport<Backend, Block: BlockT, Client, SC> {
	inner: Arc<Client>,
	justification_import_period: u32,
	select_chain: SC,
	authority_set: SharedAuthoritySet<Block::Hash, NumberFor<Block>>,
	send_voter_commands: TracingUnboundedSender<VoterCommand<Block::Hash, NumberFor<Block>>>,
	authority_set_hard_forks:
		Mutex<HashMap<Block::Hash, PendingChange<Block::Hash, NumberFor<Block>>>>,
	justification_sender: GrandpaJustificationSender<Block>,
	telemetry: Option<TelemetryHandle>,
	skip_block_justifications: Option<HashSet<Block::Hash>>,
	_phantom: PhantomData<Backend>,
}

impl<Backend, Block: BlockT, Client, SC: Clone> Clone
	for GrandpaBlockImport<Backend, Block, Client, SC>
{
	fn clone(&self) -> Self {
		GrandpaBlockImport {
			inner: self.inner.clone(),
			justification_import_period: self.justification_import_period,
			select_chain: self.select_chain.clone(),
			authority_set: self.authority_set.clone(),
			send_voter_commands: self.send_voter_commands.clone(),
			authority_set_hard_forks: Mutex::new(self.authority_set_hard_forks.lock().clone()),
			justification_sender: self.justification_sender.clone(),
			telemetry: self.telemetry.clone(),
			skip_block_justifications: self.skip_block_justifications.clone(),
			_phantom: PhantomData,
		}
	}
}

#[async_trait::async_trait]
impl<BE, Block: BlockT, Client, SC> JustificationImport<Block>
	for GrandpaBlockImport<BE, Block, Client, SC>
where
	NumberFor<Block>: finality_grandpa::BlockNumberOps,
	BE: Backend<Block>,
	Client: ClientForGrandpa<Block, BE>,
	Client::Api: sp_api::ApiExt<Block> + sp_consensus_grandpa::PqGrandpaConsensusApi<Block>,
	SC: SelectChain<Block>,
{
	type Error = ConsensusError;

	async fn on_start(&mut self) -> Vec<(Block::Hash, NumberFor<Block>)> {
		let mut out = Vec::new();
		let chain_info = self.inner.info();

		// Request justifications for stored effective blocks, which may be above the best block
		// during header-only sync.
		let pending_changes: Vec<_> =
			self.authority_set.inner().pending_changes().cloned().collect();

		for pending_change in pending_changes {
			if pending_change.delay_kind == DelayKind::Finalized &&
				pending_change.effective_number() > chain_info.finalized_number
			{
				let effective_block_hash = if !pending_change.delay.is_zero() {
					self.select_chain
						.finality_target(
							pending_change.canon_hash,
							Some(pending_change.effective_number()),
						)
						.await
				} else {
					Ok(pending_change.canon_hash)
				};

				if let Ok(hash) = effective_block_hash {
					if let Ok(Some(header)) = self.inner.header(hash) {
						if *header.number() == pending_change.effective_number() {
							out.push((header.hash(), *header.number()));
						}
					}
				}
			}
		}

		// Also request any boundary justifications missing for already-finalized ordinary
		// PQ handoffs recovered from a legacy database so this node can serve finality
		// and warp proofs across the transition.
		if let Ok(Some(mut missing)) = crate::aux_schema::load_decode::<
			_,
			Vec<crate::MissingFinalizedJustification<Block::Hash, NumberFor<Block>>>,
		>(&*self.inner, crate::PQ_MISSING_JUSTIFICATIONS_KEY)
		{
			let before_len = missing.len();
			missing.retain(|entry| {
				!matches!(
					self.inner.stored_justifications(entry.hash),
					Ok(Some(justifications)) if justifications.get(GRANDPA_ENGINE_ID).is_some()
				)
			});
			if missing.len() != before_len {
				let _ = if missing.is_empty() {
					self.inner.insert_aux(&[], &[crate::PQ_MISSING_JUSTIFICATIONS_KEY])
				} else {
					let encoded = missing.encode();
					self.inner.insert_aux(
						&[(crate::PQ_MISSING_JUSTIFICATIONS_KEY, encoded.as_slice())],
						&[],
					)
				};
			}
			for entry in missing {
				if !out.iter().any(|(h, _)| h == &entry.hash) {
					out.push((entry.hash, entry.number));
				}
			}
		}

		out
	}

	async fn import_justification(
		&mut self,
		hash: Block::Hash,
		number: NumberFor<Block>,
		justification: Justification,
	) -> Result<(), Self::Error> {
		// this justification was requested by the sync service, therefore we
		// are not sure if it should enact a change or not. it could have been a
		// request made as part of initial sync but that means the justification
		// wasn't part of the block and was requested asynchronously, probably
		// makes sense to log in that case.
		GrandpaBlockImport::import_justification(self, hash, number, justification, false, false)
	}
}

enum AppliedChanges<H, N> {
	Standard(bool), // true if the change is ready to be applied (i.e. it's a root)
	Forced(NewAuthoritySet<H, N>),
	None,
}

impl<H, N> AppliedChanges<H, N> {
	fn needs_justification(&self) -> bool {
		match *self {
			AppliedChanges::Standard(_) => true,
			AppliedChanges::Forced(_) | AppliedChanges::None => false,
		}
	}
}

struct PendingSetChanges<Block: BlockT> {
	just_in_case: Option<(
		AuthoritySet<Block::Hash, NumberFor<Block>>,
		SharedDataLockedUpgradable<AuthoritySet<Block::Hash, NumberFor<Block>>>,
	)>,
	applied_changes: AppliedChanges<Block::Hash, NumberFor<Block>>,
	do_pause: bool,
}

impl<Block: BlockT> PendingSetChanges<Block> {
	// revert the pending set change explicitly.
	fn revert(self) {}

	fn defuse(mut self) -> (AppliedChanges<Block::Hash, NumberFor<Block>>, bool) {
		self.just_in_case = None;
		let applied_changes = std::mem::replace(&mut self.applied_changes, AppliedChanges::None);
		(applied_changes, self.do_pause)
	}
}

impl<Block: BlockT> Drop for PendingSetChanges<Block> {
	fn drop(&mut self) {
		if let Some((old_set, mut authorities)) = self.just_in_case.take() {
			*authorities.upgrade() = old_set;
		}
	}
}

/// Decode a scheduled or forced change emitted by a legacy GRANDPA runtime.
pub fn find_legacy_change<N: codec::Codec>(
	header: &impl HeaderT,
	forced: bool,
) -> Option<(Option<N>, ScheduledChange<N>)> {
	header.digest().convert_first(|log| {
		let (id, item) = log.as_consensus()?;
		if id != GRANDPA_ENGINE_ID {
			return None
		}
		let mut input = &item[..];
		let kind = u8::decode(&mut input).ok()?;
		let (median, list) = if !forced && kind == 1 {
			(
				None,
				subtensor_pq_consensus::PqAuthorityId::decode_legacy_weighted_authorities_from(
					&mut input,
				)?,
			)
		} else if forced && kind == 2 {
			(
				Some(codec::Decode::decode(&mut input).ok()?),
				subtensor_pq_consensus::PqAuthorityId::decode_legacy_weighted_authorities_from(
					&mut input,
				)?,
			)
		} else {
			return None
		};
		let delay = codec::Decode::decode(&mut input).ok()?;
		if !input.is_empty() {
			return None
		}
		Some((median, ScheduledChange { next_authorities: list, delay }))
	})
}

/// Exact-length decoder for a canonical `ConsensusLog::ScheduledChange` digest.
pub(crate) fn find_scheduled_change_exact<B: BlockT>(
	header: &B::Header,
) -> Option<ScheduledChange<NumberFor<B>>> {
	header.digest().convert_first(|log| {
		let (id, item) = log.as_consensus()?;
		if id != GRANDPA_ENGINE_ID {
			return None;
		}
		match ConsensusLog::<NumberFor<B>>::decode_all(&mut &item[..]).ok()? {
			ConsensusLog::ScheduledChange(change) => Some(change),
			_ => None,
		}
	})
}

/// Exact-length decoder for a canonical `ConsensusLog::ForcedChange` digest.
pub(crate) fn find_forced_change_exact<B: BlockT>(
	header: &B::Header,
) -> Option<(NumberFor<B>, ScheduledChange<NumberFor<B>>)> {
	header.digest().convert_first(|log| {
		let (id, item) = log.as_consensus()?;
		if id != GRANDPA_ENGINE_ID {
			return None;
		}
		match ConsensusLog::<NumberFor<B>>::decode_all(&mut &item[..]).ok()? {
			ConsensusLog::ForcedChange(median, change) => Some((median, change)),
			_ => None,
		}
	})
}

/// Stateless scheduled-change decoder for warp proofs and pruned ancient imports.
///
/// Exact-length canonical SCALE (`PqAuthorityId` >= 33 bytes) and exact-length legacy raw
/// (32 bytes) digests are disjoint for every non-empty authority list.
pub(crate) fn find_scheduled_change_stateless<B: BlockT>(
	header: &B::Header,
	allow_legacy: bool,
) -> Option<ScheduledChange<NumberFor<B>>> {
	if let Some(change) = find_scheduled_change_exact::<B>(header) {
		return Some(change);
	}
	if allow_legacy {
		return find_legacy_change::<NumberFor<B>>(header, false).map(|(_, change)| change);
	}
	None
}

/// Stateless forced-change decoder for pruned ancient block imports.
pub(crate) fn find_forced_change_stateless<B: BlockT>(
	header: &B::Header,
) -> Option<(NumberFor<B>, ScheduledChange<NumberFor<B>>)> {
	if let Some(change) = find_forced_change_exact::<B>(header) {
		return Some(change);
	}
	find_legacy_change::<NumberFor<B>>(header, true)
		.and_then(|(median, change)| median.map(|m| (m, change)))
}

/// Checks the given header for a consensus digest signalling a **standard** scheduled change and
/// extracts it.
pub fn find_scheduled_change<B: BlockT>(
	header: &B::Header,
) -> Option<ScheduledChange<NumberFor<B>>> {
	let id = OpaqueDigestItemId::Consensus(&GRANDPA_ENGINE_ID);

	let filter_log = |log: ConsensusLog<NumberFor<B>>| match log {
		ConsensusLog::ScheduledChange(change) => Some(change),
		_ => None,
	};

	// find the first consensus digest with the right ID which converts to
	// the right kind of consensus log.
	header.digest().convert_first(|l| l.try_to(id).and_then(filter_log))
}

/// Checks the given header for a consensus digest signalling a **forced** scheduled change and
/// extracts it.
pub fn find_forced_change<B: BlockT>(
	header: &B::Header,
) -> Option<(NumberFor<B>, ScheduledChange<NumberFor<B>>)> {
	let id = OpaqueDigestItemId::Consensus(&GRANDPA_ENGINE_ID);

	let filter_log = |log: ConsensusLog<NumberFor<B>>| match log {
		ConsensusLog::ForcedChange(delay, change) => Some((delay, change)),
		_ => None,
	};

	// find the first consensus digest with the right ID which converts to
	// the right kind of consensus log.
	header.digest().convert_first(|l| l.try_to(id).and_then(filter_log))
}

impl<BE, Block: BlockT, Client, SC> GrandpaBlockImport<BE, Block, Client, SC>
where
	NumberFor<Block>: finality_grandpa::BlockNumberOps,
	BE: Backend<Block>,
	Client: ClientForGrandpa<Block, BE>,
	Client::Api: GrandpaApi<Block>
		+ sp_api::ApiExt<Block>
		+ sp_consensus_grandpa::PqGrandpaConsensusApi<Block>,
	for<'a> &'a Client: BlockImport<Block, Error = ConsensusError>,
{
	fn skip_block_justifications(&self, hash: &Block::Hash) -> bool {
		self.skip_block_justifications
			.as_ref()
			.map(|hashes| hashes.contains(hash))
			.unwrap_or(false)
	}
	// check for a new authority set change.
	fn check_new_change(
		&self,
		header: &Block::Header,
		hash: Block::Hash,
		skip_state: bool,
	) -> Result<Option<PendingChange<Block::Hash, NumberFor<Block>>>, ConsensusError> {
		// check for forced authority set hard forks
		if let Some(change) = self.authority_set_hard_forks.lock().get(&hash) {
			return Ok(Some(change.clone()));
		}

		if header.number().is_zero() {
			return Ok(None);
		}

		// Select the authority codec from the parent state that executed this block,
		// propagating lookup errors instead of silently dropping handoff digests.
		// During header-only / light-state sync (`StateAction::Skip`), parent state may
		// intentionally not exist on disk; fall back to stateless exact-length decoding
		// while still forbidding legacy digests once the tracked authority set is PQ.
		let runtime_api = self.inner.runtime_api();
		let (has_pq_api, allow_legacy_digest) = match runtime_api
			.has_api_with::<dyn sp_consensus_grandpa::PqGrandpaConsensusApi<Block>, _>(
				*header.parent_hash(),
				|v| v >= 3,
			) {
			Ok(false) => (false, true),
			Ok(true) => {
				let pq_from_set_id =
					runtime_api.pq_grandpa_from_set_id(*header.parent_hash()).map_err(|e| {
						ConsensusError::ClientImport(format!(
							"Could not inspect PQ GRANDPA activation at parent {:?}: {e}",
							header.parent_hash(),
						))
					})?;
				let current_set_id = self.current_set_id(*header.parent_hash())?;
				let allow_legacy = !sp_consensus_grandpa::slh_grandpa_enabled(
					current_set_id.saturating_add(1),
					pq_from_set_id,
				);
				(true, allow_legacy)
			},
			Err(_) if skip_state => {
				let inner = self.authority_set.inner();
				let activation = self.authority_set.merge_pq_grandpa_activation(&inner);
				let allow_legacy = !sp_consensus_grandpa::slh_grandpa_enabled(
					inner.set_id.saturating_add(1),
					activation.value(),
				) && matches!(
					crate::authorities::authorities_use_pq(&inner.current_authorities),
					Ok(false)
				);
				(true, allow_legacy)
			},
			Err(e) => {
				return Err(ConsensusError::ClientImport(format!(
					"Could not inspect GRANDPA authority codec at parent {:?}: {e}",
					header.parent_hash(),
				)));
			},
		};
		// check for forced change. Pre-PQ runtimes (including runtime-first 501 rollouts
		// while all voters are classical) emit raw 32-byte legacy digests so v498 nodes
		// decode them identically; canonical and legacy non-empty lists are disjoint.
		let forced_change = if !has_pq_api {
			find_legacy_change::<NumberFor<Block>>(header, true)
				.and_then(|(median, change)| median.map(|m| (m, change)))
		} else {
			find_forced_change_exact::<Block>(header).or_else(|| {
				allow_legacy_digest
					.then(|| {
						find_legacy_change::<NumberFor<Block>>(header, true)
							.and_then(|(median, change)| median.map(|m| (m, change)))
					})
					.flatten()
			})
		};
		if let Some((median_last_finalized, change)) = forced_change {
			return Ok(Some(PendingChange {
				next_authorities: change.next_authorities,
				delay: change.delay,
				canon_height: *header.number(),
				canon_hash: hash,
				delay_kind: DelayKind::Best { median_last_finalized },
			}));
		}

		// check normal scheduled change.
		let scheduled_change = if !has_pq_api {
			find_legacy_change::<NumberFor<Block>>(header, false).map(|(_, change)| change)
		} else {
			find_scheduled_change_exact::<Block>(header).or_else(|| {
				allow_legacy_digest
					.then(|| {
						find_legacy_change::<NumberFor<Block>>(header, false)
							.map(|(_, change)| change)
					})
					.flatten()
			})
		};
		let Some(change) = scheduled_change else {
			return Ok(None);
		};
		Ok(Some(PendingChange {
			next_authorities: change.next_authorities,
			delay: change.delay,
			canon_height: *header.number(),
			canon_hash: hash,
			delay_kind: DelayKind::Finalized,
		}))
	}

	fn make_authorities_changes(
		&self,
		block: &mut BlockImportParams<Block>,
		hash: Block::Hash,
		initial_sync: bool,
	) -> Result<PendingSetChanges<Block>, ConsensusError> {
		// For warp synced block we can skip authority set change tracking for warp synced blocks,
		// because authority sets will be reconstructed after sync completes from the finalized
		// state.
		if block.origin == BlockOrigin::WarpSync {
			return Ok(PendingSetChanges {
				just_in_case: None,
				applied_changes: AppliedChanges::None,
				do_pause: false,
			});
		}

		// when we update the authorities, we need to hold the lock
		// until the block is written to prevent a race if we need to restore
		// the old authority set on error or panic.
		struct InnerGuard<'a, H, N> {
			old: Option<AuthoritySet<H, N>>,
			guard: Option<SharedDataLocked<'a, AuthoritySet<H, N>>>,
		}

		impl<'a, H, N> InnerGuard<'a, H, N> {
			fn as_mut(&mut self) -> &mut AuthoritySet<H, N> {
				self.guard.as_mut().expect("only taken on deconstruction; qed")
			}

			fn set_old(&mut self, old: AuthoritySet<H, N>) {
				if self.old.is_none() {
					// ignore "newer" old changes.
					self.old = Some(old);
				}
			}

			fn consume(
				mut self,
			) -> Option<(AuthoritySet<H, N>, SharedDataLocked<'a, AuthoritySet<H, N>>)>
			{
				self.old
					.take()
					.map(|old| (old, self.guard.take().expect("only taken on deconstruction; qed")))
			}
		}

		impl<'a, H, N> Drop for InnerGuard<'a, H, N> {
			fn drop(&mut self) {
				if let (Some(mut guard), Some(old)) = (self.guard.take(), self.old.take()) {
					*guard = old;
				}
			}
		}

		let number = *(block.header.number());
		let skip_state = matches!(block.state_action, sc_consensus::StateAction::Skip);
		let maybe_change = self.check_new_change(&block.header, hash, skip_state)?;

		// returns a function for checking whether a block is a descendent of another
		// consistent with querying client directly after importing the block.
		let parent_hash = *block.header.parent_hash();
		let is_descendent_of = is_descendent_of(&*self.inner, Some((hash, parent_hash)));

		let mut guard = InnerGuard { guard: Some(self.authority_set.inner_locked()), old: None };

		// whether to pause the old authority set -- happens after import
		// of a forced change block.
		let mut do_pause = false;

		// add any pending changes.
		if let Some(change) = maybe_change {
			let old = guard.as_mut().clone();
			guard.set_old(old);

			if let DelayKind::Best { .. } = change.delay_kind {
				do_pause = true;
			}

			guard
				.as_mut()
				.add_pending_change(change, &is_descendent_of)
				.map_err(|e| ConsensusError::ClientImport(e.to_string()))?;
		}

		let applied_changes = {
			let forced_change_set = guard
				.as_mut()
				.apply_forced_changes(
					hash,
					number,
					&is_descendent_of,
					initial_sync,
					self.telemetry.clone(),
				)
				.map_err(|e| ConsensusError::ClientImport(e.to_string()))
				.map_err(ConsensusError::from)?;

			if let Some((median_last_finalized_number, new_set)) = forced_change_set {
				let new_authorities = {
					let (set_id, new_authorities) = new_set.current();

					// we will use the median last finalized number as a hint
					// for the canon block the new authority set should start
					// with. we use the minimum between the median and the local
					// best finalized block.
					let best_finalized_number = self.inner.info().finalized_number;
					let canon_number = best_finalized_number.min(median_last_finalized_number);
					let canon_hash = self.inner.hash(canon_number)
							.map_err(|e| ConsensusError::ClientImport(e.to_string()))?
							.expect(
								"the given block number is less or equal than the current best finalized number; \
								 current best finalized number must exist in chain; qed."
							);

					NewAuthoritySet {
						canon_number,
						canon_hash,
						set_id,
						authorities: new_authorities.to_vec(),
					}
				};
				let old = ::std::mem::replace(guard.as_mut(), new_set);
				guard.set_old(old);

				AppliedChanges::Forced(new_authorities)
			} else {
				let did_standard = guard
					.as_mut()
					.enacts_standard_change(hash, number, &is_descendent_of)
					.map_err(|e| ConsensusError::ClientImport(e.to_string()))
					.map_err(ConsensusError::from)?;

				if let Some(root) = did_standard {
					AppliedChanges::Standard(root)
				} else {
					AppliedChanges::None
				}
			}
		};

		// consume the guard safely and write necessary changes.
		let just_in_case = guard.consume();
		if let Some((_, ref authorities)) = just_in_case {
			let authorities_change = match applied_changes {
				AppliedChanges::Forced(ref new) => Some(new),
				AppliedChanges::Standard(_) => None, // the change isn't actually applied yet.
				AppliedChanges::None => None,
			};

			crate::aux_schema::update_authority_set::<Block, _, _>(
				authorities,
				authorities_change,
				|insert| {
					block
						.auxiliary
						.extend(insert.iter().map(|(k, v)| (k.to_vec(), Some(v.to_vec()))))
				},
			);
		}

		let just_in_case = just_in_case.map(|(o, i)| (o, i.release_mutex()));

		Ok(PendingSetChanges { just_in_case, applied_changes, do_pause })
	}

	/// Read current set id form a given state.
	fn current_set_id(&self, hash: Block::Hash) -> Result<SetId, ConsensusError> {
		let runtime_version = self.inner.runtime_api().version(hash).map_err(|e| {
			ConsensusError::ClientImport(format!(
				"Unable to retrieve current runtime version. {}",
				e
			))
		})?;

		if runtime_version
			.api_version(&<dyn GrandpaApi<Block>>::ID)
			.map_or(false, |v| v < 3)
		{
			// The new API is not supported in this runtime. Try reading directly from storage.
			// This code may be removed once warp sync to an old runtime is no longer needed.
			for prefix in ["GrandpaFinality", "Grandpa"] {
				let k = [
					sp_crypto_hashing::twox_128(prefix.as_bytes()),
					sp_crypto_hashing::twox_128(b"CurrentSetId"),
				]
				.concat();
				if let Ok(Some(id)) =
					self.inner.storage(hash, &sc_client_api::StorageKey(k.to_vec()))
				{
					if let Ok(id) = SetId::decode(&mut id.0.as_ref()) {
						return Ok(id);
					}
				}
			}
			Err(ConsensusError::ClientImport("Unable to retrieve current set id.".into()))
		} else {
			self.inner
				.runtime_api()
				.current_set_id(hash)
				.map_err(|e| ConsensusError::ClientImport(e.to_string()))
		}
	}

	/// Import whole new state and reset authority set.
	async fn import_state(
		&self,
		mut block: BlockImportParams<Block>,
	) -> Result<ImportResult, ConsensusError> {
		let hash = block.post_hash();
		let number = *block.header.number();
		let new_authority_set = |set_id, authorities: AuthorityList| -> Result<_, ConsensusError> {
			let authority_set = AuthoritySet::new(
				authorities.clone(),
				set_id,
				fork_tree::ForkTree::new(),
				Vec::new(),
				AuthoritySetChanges::empty(),
			)
			.ok_or_else(|| ConsensusError::ClientImport("Invalid authority list".into()))?;
			let new_set =
				NewAuthoritySet { canon_number: number, canon_hash: hash, set_id, authorities };
			Ok((authority_set, new_set))
		};
		let verified_set = match self.authority_set.warp_sync_authority_set(&hash) {
			Some(set) => Some(set),
			None => crate::aux_schema::load_warp_sync_authority_set(&*self.inner, &hash)
				.map_err(|e| ConsensusError::ClientImport(e.to_string()))?,
		};

		let pending_change_key =
			[sp_core::hashing::twox_128(b"Grandpa"), sp_core::hashing::twox_128(b"PendingChange")]
				.concat();
		if matches!(
			block.state_action,
			sc_consensus::StateAction::ApplyChanges(sc_consensus::StorageChanges::Import)
		) {
			let state_root = *block.header.state_root();
			let has_pending_change = self
				.inner
				.partial_state_storage(state_root, &sc_client_api::StorageKey(pending_change_key))
				.map_err(|e| ConsensusError::ClientImport(e.to_string()))?
				.is_some();
			if has_pending_change {
				return Err(ConsensusError::ClientImport(
						"Cannot initialize GRANDPA authority set from state snapshot while a delayed PendingChange is active because the signing set alone cannot restore its pending handoff".into(),
					));
			}
		}

		// Light-state sync downloads state for an already-finalized header. The
		// InChain path keeps its existing voter state. For an unknown header, only
		// a verified warp proof supplies the signing set ID. Runtime CurrentSetId
		// may have counted a scheduled change superseded by a forced handoff.
		let (set_id, authorities) = verified_set.ok_or_else(|| ConsensusError::ClientImport(
			"Cannot import an unknown GRANDPA snapshot without an authority set verified for its target hash".into()
		))?;
		let (authority_set, new_set) = new_authority_set(set_id, authorities)?;
		let activation = authority_set.effective_pq_activation();
		crate::aux_schema::update_authority_set::<Block, _, _>(
			&authority_set,
			Some(&new_set),
			|insert| {
				block
					.auxiliary
					.extend(insert.iter().map(|(key, value)| (key.to_vec(), Some(value.to_vec()))));
			},
		);
		// Persist the verified warp-sync snapshot as the recovery floor so reopening
		// this database never walks backward into a normal warp-sync header gap.
		block
			.auxiliary
			.push((crate::PQ_WARP_FLOOR_KEY.to_vec(), Some((hash, number).encode())));
		block.auxiliary.push((
			crate::PQ_ACTIVATION_SET_ID_KEY.to_vec(),
			activation.value().map(|id| id.encode()),
		));
		block
			.auxiliary
			.push((crate::aux_schema::WARP_SYNC_AUTHORITY_SET_KEY.to_vec(), None));
		block.finalized = true;
		let import_result = (&*self.inner).import_block(block).await;
		match import_result {
			Ok(ImportResult::Imported(aux)) => {
				self.authority_set_hard_forks.lock().clear();
				*self.authority_set.inner_locked() = authority_set;
				self.authority_set.reset_pq_grandpa_from_set_id(activation);
				self.authority_set.clear_warp_sync_authority_set();
				let _ = self
					.send_voter_commands
					.unbounded_send(VoterCommand::ChangeAuthorities(new_set));
				Ok(ImportResult::Imported(aux))
			},
			Ok(r) => Ok(r),
			Err(e) => Err(ConsensusError::ClientImport(e.to_string())),
		}
	}
}

#[async_trait::async_trait]
impl<BE, Block: BlockT, Client, SC> BlockImport<Block> for GrandpaBlockImport<BE, Block, Client, SC>
where
	NumberFor<Block>: finality_grandpa::BlockNumberOps,
	BE: Backend<Block>,
	Client: ClientForGrandpa<Block, BE>,
	Client::Api: GrandpaApi<Block>
		+ sp_api::ApiExt<Block>
		+ sp_consensus_grandpa::PqGrandpaConsensusApi<Block>,
	for<'a> &'a Client: BlockImport<Block, Error = ConsensusError>,
	SC: Send + Sync,
{
	type Error = ConsensusError;

	async fn import_block(
		&self,
		mut block: BlockImportParams<Block>,
	) -> Result<ImportResult, Self::Error> {
		let hash = block.post_hash();
		let number = *block.header.number();

		// early exit if block already in chain, otherwise the check for
		// authority changes will error when trying to re-import a change block
		match self.inner.status(hash) {
			Ok(BlockStatus::InChain) => {
				// Strip justifications when re-importing an existing block.
				let _justifications = block.justifications.take();
				return (&*self.inner).import_block(block).await;
			},
			Ok(BlockStatus::Unknown) => {},
			Err(e) => return Err(ConsensusError::ClientImport(e.to_string())),
		}

		if block.with_state() {
			return self.import_state(block).await;
		}

		if number <= self.inner.info().finalized_number {
			// Importing an old block (e.g. gap sync where parent state may be pruned).
			// Detect authority changes statelessly so pruned state never skips a change.
			let mut pending_changes = None;
			let has_change = self.authority_set_hard_forks.lock().contains_key(&hash) ||
				find_forced_change_stateless::<Block>(&block.header).is_some() ||
				find_scheduled_change_stateless::<Block>(&block.header, true).is_some();
			if has_change {
				if block.justifications.is_none() {
					if self.skip_block_justifications(&hash) {
						log::warn!(
							"Justifications were skipped for block #{} {:?}.",
							block.header.number(),
							hash
						);
					} else {
						return Err(ConsensusError::ClientImport(
							"Justification required when importing \
							an old block with authority set change."
								.into(),
						));
					}
				}
				let mut authority_set = self.authority_set.inner_locked();
				let old_set = authority_set.clone();
				authority_set
					.authority_set_changes
					.insert(number)
					.map_err(|e| ConsensusError::ClientImport(e.to_string()))?;

				crate::aux_schema::update_authority_set::<Block, _, _>(
					&authority_set,
					None,
					|insert| {
						block
							.auxiliary
							.extend(insert.iter().map(|(k, v)| (k.to_vec(), Some(v.to_vec()))))
					},
				);

				// The authority set remains locked until the block is imported.
				// This ensures the in memory authority set cannot diverge from the DB one.
				// If the block import fails, the authority set is not committed on the DB.
				pending_changes = Some(PendingSetChanges::<Block> {
					just_in_case: Some((old_set, authority_set.release_mutex())),
					applied_changes: AppliedChanges::None,
					do_pause: false,
				});
			}

			let import_result = self.inner.import_block(block).await;
			if let Some(pending_changes) = pending_changes {
				match &import_result {
					Ok(ImportResult::Imported(_)) => {
						pending_changes.defuse();
					},
					other => {
						debug!(
							target: LOG_TARGET,
							"Restoring old authority set after unsuccessful block import: {other:?}"
						);
						pending_changes.revert();
					},
				}
			}

			return import_result;
		}

		// on initial sync we will restrict logging under info to avoid spam.
		let initial_sync = block.origin == BlockOrigin::NetworkInitialSync;

		let pending_changes = self.make_authorities_changes(&mut block, hash, initial_sync)?;

		// we don't want to finalize on `inner.import_block`
		let mut justifications = block.justifications.take();
		let import_result = (&*self.inner).import_block(block).await;

		let mut imported_aux = {
			match import_result {
				Ok(ImportResult::Imported(aux)) => aux,
				Ok(r) => {
					debug!(
						target: LOG_TARGET,
						"Restoring old authority set after block import result: {:?}", r,
					);
					pending_changes.revert();
					return Ok(r);
				},
				Err(e) => {
					debug!(
						target: LOG_TARGET,
						"Restoring old authority set after block import error: {}", e,
					);
					pending_changes.revert();
					return Err(ConsensusError::ClientImport(e.to_string()));
				},
			}
		};

		let (applied_changes, do_pause) = pending_changes.defuse();

		// Send the pause signal after import but BEFORE sending a `ChangeAuthorities` message.
		if do_pause {
			let _ = self.send_voter_commands.unbounded_send(VoterCommand::Pause(
				"Forced change scheduled after inactivity".to_string(),
			));
		}

		let needs_justification = applied_changes.needs_justification();

		match applied_changes {
			AppliedChanges::Forced(new) => {
				self.authority_set.sync_pq_grandpa_activation();
				if let crate::authorities::PqGrandpaActivation::Legacy(Some(set_id)) =
					self.authority_set.inner().effective_pq_activation()
				{
					crate::persist_pq_activation_set_id(&*self.inner, set_id);
				}
				// NOTE: when we do a force change we are "discrediting" the old set so we
				// ignore any justifications from them. this block may contain a justification
				// which should be checked and imported below against the new authority
				// triggered by this forced change. the new grandpa voter will start at the
				// last median finalized block (which is before the block that enacts the
				// change), full nodes syncing the chain will not be able to successfully
				// import justifications for those blocks since their local authority set view
				// is still of the set before the forced change was enacted, still after #1867
				// they should import the block and discard the justification, and they will
				// then request a justification from sync if it's necessary (which they should
				// then be able to successfully validate).
				let _ =
					self.send_voter_commands.unbounded_send(VoterCommand::ChangeAuthorities(new));

				// we must clear all pending justifications requests, presumably they won't be
				// finalized hence why this forced changes was triggered
				imported_aux.clear_justification_requests = true;
			},
			AppliedChanges::Standard(false) => {
				// we can't apply this change yet since there are other dependent changes that we
				// need to apply first, drop any justification that might have been provided with
				// the block to make sure we request them from `sync` which will ensure they'll be
				// applied in-order.
				justifications.take();
			},
			_ => {},
		}

		let grandpa_justification =
			justifications.and_then(|just| just.into_justification(GRANDPA_ENGINE_ID));

		match grandpa_justification {
			Some(justification) => {
				if environment::should_process_justification(
					&*self.inner,
					self.justification_import_period,
					number,
					needs_justification,
				) {
					let import_res = self.import_justification(
						hash,
						number,
						(GRANDPA_ENGINE_ID, justification),
						needs_justification,
						initial_sync,
					);

					import_res.unwrap_or_else(|err| {
						if needs_justification {
							debug!(
								target: LOG_TARGET,
								"Requesting justification from peers due to imported block #{} that enacts authority set change with invalid justification: {}",
								number,
								err
							);
							imported_aux.bad_justification = true;
							imported_aux.needs_justification = true;
						}
					});
				} else {
					debug!(
						target: LOG_TARGET,
						"Ignoring unnecessary justification for block #{}",
						number,
					);
				}
			},
			None => {
				if needs_justification {
					debug!(
						target: LOG_TARGET,
						"Imported unjustified block #{} that enacts authority set change, waiting for finality for enactment.",
						number,
					);

					imported_aux.needs_justification = true;
				}
			},
		}

		Ok(ImportResult::Imported(imported_aux))
	}

	async fn check_block(
		&self,
		block: BlockCheckParams<Block>,
	) -> Result<ImportResult, Self::Error> {
		self.inner.check_block(block).await
	}
}

impl<Backend, Block: BlockT, Client, SC> GrandpaBlockImport<Backend, Block, Client, SC> {
	pub(crate) fn new(
		inner: Arc<Client>,
		justification_import_period: u32,
		select_chain: SC,
		authority_set: SharedAuthoritySet<Block::Hash, NumberFor<Block>>,
		send_voter_commands: TracingUnboundedSender<VoterCommand<Block::Hash, NumberFor<Block>>>,
		authority_set_hard_forks: Vec<(SetId, PendingChange<Block::Hash, NumberFor<Block>>)>,
		justification_sender: GrandpaJustificationSender<Block>,
		telemetry: Option<TelemetryHandle>,
		skip_block_justifications: Option<HashSet<Block::Hash>>,
	) -> GrandpaBlockImport<Backend, Block, Client, SC> {
		// check for and apply any forced authority set hard fork that applies
		// to the *current* authority set.
		if let Some((_, change)) = authority_set_hard_forks
			.iter()
			.find(|(set_id, _)| *set_id == authority_set.set_id())
		{
			authority_set.inner().current_authorities = change.next_authorities.clone();
		}

		// index authority set hard forks by block hash so that they can be used
		// by any node syncing the chain and importing a block hard fork
		// authority set changes.
		let authority_set_hard_forks = authority_set_hard_forks
			.into_iter()
			.map(|(_, change)| (change.canon_hash, change))
			.collect::<HashMap<_, _>>();

		// check for and apply any forced authority set hard fork that apply to
		// any *pending* standard changes, checking by the block hash at which
		// they were announced.
		{
			let mut authority_set = authority_set.inner();

			authority_set.pending_standard_changes =
				authority_set.pending_standard_changes.clone().map(&mut |hash, _, original| {
					authority_set_hard_forks.get(hash).cloned().unwrap_or(original)
				});
		}

		GrandpaBlockImport {
			inner,
			justification_import_period,
			select_chain,
			authority_set,
			send_voter_commands,
			authority_set_hard_forks: Mutex::new(authority_set_hard_forks),
			justification_sender,
			telemetry,
			skip_block_justifications,
			_phantom: PhantomData,
		}
	}
}

impl<BE, Block: BlockT, Client, SC> GrandpaBlockImport<BE, Block, Client, SC>
where
	BE: Backend<Block>,
	Client: ClientForGrandpa<Block, BE>,
	Client::Api: sp_api::ApiExt<Block> + sp_consensus_grandpa::PqGrandpaConsensusApi<Block>,
	NumberFor<Block>: finality_grandpa::BlockNumberOps,
{
	/// Import a block justification and finalize the block.
	///
	/// If `enacts_change` is set to true, then finalizing this block *must*
	/// enact an authority set change, the function will panic otherwise.
	pub(crate) fn import_justification(
		&self,
		hash: Block::Hash,
		number: NumberFor<Block>,
		justification: Justification,
		enacts_change: bool,
		initial_sync: bool,
	) -> Result<(), ConsensusError> {
		if justification.0 != GRANDPA_ENGINE_ID {
			// TODO: the import queue needs to be refactored to be able dispatch to the correct
			// `JustificationImport` instance based on `ConsensusEngineId`, or we need to build a
			// justification import pipeline similar to what we do for `BlockImport`. In the
			// meantime we'll just drop the justification, since this is only used for BEEFY which
			// is still WIP.
			return Ok(());
		}

		if !enacts_change {
			if let Ok(Some(mut missing)) = crate::aux_schema::load_decode::<
				_,
				Vec<crate::MissingFinalizedJustification<Block::Hash, NumberFor<Block>>>,
			>(&*self.inner, crate::PQ_MISSING_JUSTIFICATIONS_KEY)
			{
				if let Some(pos) =
					missing.iter().position(|entry| entry.hash == hash && entry.number == number)
				{
					let entry = &missing[pos];
					let already_present = self
						.inner
						.stored_justifications(hash)
						.map_err(|e| ConsensusError::ClientImport(e.to_string()))?
						.is_some_and(|justifications| {
							justifications.get(GRANDPA_ENGINE_ID).is_some()
						});
					if !already_present {
						let voters = VoterSet::new(entry.authorities.clone()).ok_or_else(|| {
							ConsensusError::ClientImport(
								"Invalid recovered GRANDPA authority set for missing justification"
									.into(),
							)
						})?;
						let activation =
							crate::authorities::pq_activation_for_voters(entry.set_id, &voters);
						if !activation.is_available() {
							return Err(ConsensusError::ClientImport(
								"Cannot verify recovered GRANDPA justification for invalid authority set"
									.into(),
							));
						}
						let verified = GrandpaJustification::<Block>::decode_and_verify_finalizes_with_activation(
							&justification.1,
							(hash, number),
							entry.set_id,
							&voters,
							activation.value(),
						)
						.map_err(|e| match e {
							sp_blockchain::Error::OutdatedJustification => {
								ConsensusError::OutdatedJustification
							},
							_ => ConsensusError::ClientImport(e.to_string()),
						})?;
						self.inner
							.append_justification(
								hash,
								(GRANDPA_ENGINE_ID, verified.encode_with_legacy()),
							)
							.map_err(|e| ConsensusError::ClientImport(e.to_string()))?;
					}
					missing.remove(pos);
					let aux_res = if missing.is_empty() {
						self.inner.insert_aux(&[], &[crate::PQ_MISSING_JUSTIFICATIONS_KEY])
					} else {
						let encoded = missing.encode();
						self.inner.insert_aux(
							&[(crate::PQ_MISSING_JUSTIFICATIONS_KEY, encoded.as_slice())],
							&[],
						)
					};
					aux_res.map_err(|e| ConsensusError::ClientImport(e.to_string()))?;
					return Ok(());
				}
			}
		}

		// Decode without holding the authority-set lock; verification must happen
		// under the lock so it is atomic with the finalization below.
		let decoded = GrandpaJustification::<Block>::decode_for_verification(&justification.1)
			.map_err(|e| ConsensusError::ClientImport(e.to_string()))?;

		let authority_set = self.authority_set.inner();
		let activation = self.authority_set.merge_pq_grandpa_activation(&authority_set);
		if !activation.is_available() {
			return Err(ConsensusError::ClientImport(
				"Cannot verify GRANDPA justification for invalid authority set".into(),
			));
		}

		let justification = decoded
			.verify_finalizes_with_activation(
				(hash, number),
				authority_set.set_id,
				&authority_set.current_voter_set(),
				activation.value(),
			)
			.map_err(|e| match e {
				sp_blockchain::Error::OutdatedJustification => {
					ConsensusError::OutdatedJustification
				},
				_ => ConsensusError::ClientImport(e.to_string()),
			})?;

		let result = environment::finalize_block(
			self.inner.clone(),
			&self.authority_set,
			authority_set,
			None,
			hash,
			number,
			justification.into(),
			initial_sync,
			Some(&self.justification_sender),
			self.telemetry.clone(),
		);

		match result {
			Err(CommandOrError::VoterCommand(command)) => {
				grandpa_log!(
					initial_sync,
					"👴 Imported justification for block #{} that triggers \
					command {}, signaling voter.",
					number,
					command,
				);

				// send the command to the voter
				let _ = self.send_voter_commands.unbounded_send(command);
			},
			Err(CommandOrError::Error(e)) => {
				return Err(match e {
					Error::Grandpa(error) => ConsensusError::ClientImport(error.to_string()),
					Error::Network(error) => ConsensusError::ClientImport(error),
					Error::Blockchain(error) => ConsensusError::ClientImport(error),
					Error::Client(error) => ConsensusError::ClientImport(error.to_string()),
					Error::Safety(error) => ConsensusError::ClientImport(error),
					Error::Signing(error) => ConsensusError::ClientImport(error),
					Error::Timer(error) => ConsensusError::ClientImport(error.to_string()),
					Error::RuntimeApi(error) => ConsensusError::ClientImport(error.to_string()),
				})
			},
			Ok(_) => {
				// Verification above and finalization below share the same authority-set
				// lock, so a competing finalizer cannot advance the set in between.
				// Reaching this arm with `enacts_change` set would be a genuine bug.
				assert!(
					!enacts_change,
					"returns Ok when no authority set change should be enacted; qed;"
				);
			},
		}

		Ok(())
	}
}
