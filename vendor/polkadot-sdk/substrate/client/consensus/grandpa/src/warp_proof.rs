// Copyright (C) Parity Technologies (UK) Ltd.
// This file is part of Substrate.
// SPDX-License-Identifier: GPL-3.0-or-later WITH Classpath-exception-2.0

// Substrate is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.

// Substrate is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
// GNU General Public License for more details.

// You should have received a copy of the GNU General Public License
// along with Substrate. If not, see <https://www.gnu.org/licenses/>.

//! Utilities for generating and verifying GRANDPA warp sync proofs.

use codec::{Decode, DecodeAll, Encode};

use crate::{
	best_justification, import::find_scheduled_change_stateless, AuthoritySetChanges,
	AuthoritySetHardFork, BlockNumberOps, GrandpaJustification, SharedAuthoritySet,
};
use sc_client_api::Backend as ClientBackend;
use sc_network_sync::strategy::warp::{
	EncodedProof, VerificationResult, Verifier, WarpSyncProvider,
};
use sp_blockchain::{Backend as BlockchainBackend, HeaderBackend};
use sp_consensus_grandpa::{
	AuthorityList, SetId, CLIENT_LOG_TARGET as LOG_TARGET, GRANDPA_ENGINE_ID,
};
use sp_runtime::{
	generic::BlockId,
	traits::{Block as BlockT, Header as HeaderT, NumberFor, One, Zero},
	Justifications,
};

use std::{collections::HashMap, sync::Arc};

/// Warp proof processing error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
	/// Decoding error.
	#[error("Failed to decode block hash: {0}.")]
	DecodeScale(#[from] codec::Error),
	/// Client backend error.
	#[error("{0}")]
	Client(#[from] sp_blockchain::Error),
	/// Invalid request data.
	#[error("{0}")]
	InvalidRequest(String),
	/// Invalid warp proof.
	#[error("{0}")]
	InvalidProof(String),
	/// Missing header or authority set change data.
	#[error("Missing required data to be able to answer request.")]
	MissingData,
}

/// The maximum size in bytes of the `WarpSyncProof`.
pub(super) const MAX_WARP_SYNC_PROOF_SIZE: usize = 8 * 1024 * 1024;

/// A proof of an authority set change.
#[derive(Decode, Encode, Debug)]
pub struct WarpSyncFragment<Block: BlockT> {
	/// The last block that the given authority set finalized. This block should contain a digest
	/// signaling an authority set change from which we can fetch the next authority set, unless it
	/// is an explicitly configured off-chain authority-set checkpoint.
	pub header: Block::Header,
	/// A justification for the header above which proves its finality. In order to validate it the
	/// verifier must be aware of the authorities and set id for which the justification refers to.
	pub justification: GrandpaJustification<Block>,
}

/// An accumulated proof of multiple authority set changes.
#[derive(Decode, Encode)]
pub struct WarpSyncProof<Block: BlockT> {
	proofs: Vec<WarpSyncFragment<Block>>,
	is_finished: bool,
}

#[cfg(test)]
#[path = "legacy_warp_proof_tests.rs"]
mod legacy_warp_proof_tests;

fn classify_authorities(authorities: &AuthorityList) -> Result<bool, Error> {
	crate::authorities::authorities_use_pq(authorities)
		.map_err(|()| Error::InvalidProof("Empty or zero-weight authority set".to_owned()))
}

impl<Block: BlockT> WarpSyncProof<Block> {
	/// Encode for network transfer, preserving v498 raw 32-byte legacy IDs and 64-byte
	/// signatures whenever every fragment in the proof is all-legacy.
	pub(crate) fn encode_with_legacy(&self) -> Vec<u8> {
		if !self.proofs.iter().all(|fragment| fragment.justification.is_legacy()) {
			return self.encode();
		}
		let mut out = Vec::new();
		codec::Compact(self.proofs.len() as u32).encode_to(&mut out);
		for fragment in &self.proofs {
			fragment.header.encode_to(&mut out);
			out.extend_from_slice(&fragment.justification.encode_with_legacy());
		}
		self.is_finished.encode_to(&mut out);
		out
	}

	fn decode_with_legacy(bytes: &[u8]) -> Result<Self, codec::Error> {
		if let Ok(proof) = Self::decode_all(&mut &bytes[..]) {
			return Ok(proof);
		}
		let mut input = bytes;
		let count = codec::Compact::<u32>::decode(&mut input)?.0 as usize;
		let mut proofs = Vec::with_capacity(count.min(64));
		for _ in 0..count {
			let header = Block::Header::decode(&mut input)?;
			let justification = GrandpaJustification::<Block>::decode_legacy_from(&mut input)?;
			proofs.push(WarpSyncFragment { header, justification });
		}
		let is_finished = bool::decode(&mut input)?;
		if !input.is_empty() {
			return Err("trailing bytes after legacy warp sync proof".into());
		}
		Ok(Self { proofs, is_finished })
	}

	fn push_fragment<Blockchain>(
		blockchain: &Blockchain,
		header: Block::Header,
		proofs: &mut Vec<WarpSyncFragment<Block>>,
		proofs_encoded_len: &mut usize,
	) -> Result<bool, Error>
	where
		Blockchain: BlockchainBackend<Block>,
	{
		let justification = blockchain
			.justifications(header.hash())?
			.and_then(|just| just.into_justification(GRANDPA_ENGINE_ID))
			.ok_or(Error::MissingData)?;
		let justification = GrandpaJustification::<Block>::decode_with_legacy(&justification)?;
		let proof = WarpSyncFragment { header, justification };
		let proof_size = proof.encoded_size();

		// Leave room for the encoded `Vec` length and `is_finished` flag, which are not part of
		// the fragment sizes accumulated here.
		if *proofs_encoded_len + proof_size >= MAX_WARP_SYNC_PROOF_SIZE - 50 {
			return Ok(false)
		}

		*proofs_encoded_len += proof_size;
		proofs.push(proof);
		Ok(true)
	}

	/// Generates a warp sync proof starting at the given block. It will generate authority set
	/// change proofs for all changes that happened from `begin` until the current authority set
	/// (capped by MAX_WARP_SYNC_PROOF_SIZE).
	fn generate<Backend>(
		backend: &Backend,
		begin: Block::Hash,
		set_changes: &AuthoritySetChanges<NumberFor<Block>>,
		hard_forks: &HardForks<Block>,
	) -> Result<WarpSyncProof<Block>, Error>
	where
		Backend: ClientBackend<Block>,
	{
		// TODO: cache best response (i.e. the one with lowest begin_number)
		let blockchain = backend.blockchain();

		let begin_number = blockchain
			.block_number_from_id(&BlockId::Hash(begin))?
			.ok_or_else(|| Error::InvalidRequest("Missing start block".to_string()))?;

		let finalized_number = blockchain.info().finalized_number;
		if begin_number > finalized_number {
			return Err(Error::InvalidRequest("Start block is not finalized".to_string()));
		}

		let canon_hash = blockchain.hash(begin_number)?.expect(
			"begin number is lower than finalized number; \
			 all blocks below finalized number must have been imported; \
			 qed.",
		);

		if canon_hash != begin {
			return Err(Error::InvalidRequest(
				"Start block is not in the finalized chain".to_string(),
			));
		}

		let mut latest_checkpoint = None;
		if let Some(checkpoints) = hard_forks.authority_set_checkpoints() {
			for ((hash, number), (set_id, _)) in checkpoints {
				if *number <= begin_number || *number > finalized_number {
					continue
				}
				if latest_checkpoint
					.as_ref()
					.is_some_and(|(_, latest_number, _)| number <= *latest_number)
				{
					continue
				}
				if blockchain.hash(*number)?.as_ref() == Some(hash) {
					latest_checkpoint = Some((hash, number, *set_id));
				}
			}
		}

		let (checkpoint_header, set_change_blocks) = if let Some((hash, number, set_id)) =
			latest_checkpoint
		{
			let header = blockchain.header(*hash)?.ok_or(Error::MissingData)?;
			let has_scheduled_change = find_scheduled_change_stateless::<Block>(&header, true)
				.is_some_and(|c| c.delay.is_zero());
			let expected_set_id = if has_scheduled_change {
				set_id.checked_add(1).ok_or(Error::MissingData)?
			} else {
				set_id
			};
			let changes = set_changes
				.contiguous_changes_after(expected_set_id, *number)
				.ok_or(Error::MissingData)?;
			(Some(header), changes)
		} else {
			let changes = match set_changes.iter_from(begin_number) {
				Some(changes) => changes.collect(),
				None if begin_number.is_zero() => {
					// A corrected genesis set can have complete history starting at a nonzero ID.
					let initial = hard_forks.get_new_initial_set_id().ok_or(Error::MissingData)?;
					if set_changes.first_set_id() != Some(initial) {
						return Err(Error::MissingData)
					}
					set_changes
						.contiguous_changes_after(initial, begin_number)
						.ok_or(Error::MissingData)?
				},
				None => return Err(Error::MissingData),
			};
			(None, changes)
		};

		let mut proofs = Vec::new();
		let mut proofs_encoded_len = 0;
		let mut proof_limit_reached = if let Some(header) = checkpoint_header {
			!Self::push_fragment(blockchain, header, &mut proofs, &mut proofs_encoded_len)?
		} else {
			false
		};

		for (_, last_block) in set_change_blocks {
			if proof_limit_reached {
				break
			}
			let hash = match blockchain.block_hash_from_id(&BlockId::Number(*last_block))? {
				Some(hash) => hash,
				None => {
					log::debug!(target: LOG_TARGET, "Ignorning warp proof with invalid block number.");
					return Err(Error::InvalidRequest("header number comes from previously applied set changes; corresponding hash must exist in db.".to_string()))
				},
			};

			let header = match blockchain.header(hash)? {
				Some(header) => header,
				None => {
					log::debug!(target: LOG_TARGET, "Ignorning warp proof with invalid block hash.");
					return Err(Error::InvalidRequest("header hash obtained from header number exists in db; corresponding header must exist in db too.".to_string()))
				},
			};

			// Recorded changes must contain the runtime signal that hands authority to the next
			// set. Configured hard-fork checkpoints are emitted separately above and need no such
			// signal.
			let has_scheduled_change = find_scheduled_change_stateless::<Block>(&header, true)
				.is_some_and(|c| c.delay.is_zero());
			if !has_scheduled_change {
				// if it doesn't contain a signal for standard change then the set must have changed
				// through a forced changed, in which case we stop collecting proofs as the chain of
				// trust in authority handoffs was broken.
				break;
			}

			if !Self::push_fragment(blockchain, header, &mut proofs, &mut proofs_encoded_len)? {
				proof_limit_reached = true;
				break;
			}
		}

		let is_finished = if proof_limit_reached {
			false
		} else {
			let latest_justification = best_justification(backend)?.filter(|justification| {
				// the existing best justification must be for a block higher than the
				// last authority set change. if we didn't prove any authority set
				// change then we fallback to make sure it's higher or equal to the
				// initial warp sync block.
				let limit = proofs
					.last()
					.map(|proof| proof.justification.target().0 + One::one())
					.unwrap_or(begin_number);

				justification.target().0 >= limit
			});

			if let Some(latest_justification) = latest_justification {
				let header = blockchain.header(latest_justification.target().1)?
					.expect("header hash corresponds to a justification in db; must exist in db as well; qed.");

				let proof = WarpSyncFragment { header, justification: latest_justification };

				// Check for the limit. We remove some bytes from the maximum size, because we're
				// only counting the size of the `WarpSyncFragment`s. The extra margin is here
				// to leave room for rest of the data (the size of the `Vec` and the boolean).
				if proofs_encoded_len + proof.encoded_size() >= MAX_WARP_SYNC_PROOF_SIZE - 50 {
					false
				} else {
					proofs.push(proof);
					true
				}
			} else {
				true
			}
		};

		let final_outcome = WarpSyncProof { proofs, is_finished };
		debug_assert!(final_outcome.encoded_size() <= MAX_WARP_SYNC_PROOF_SIZE);
		Ok(final_outcome)
	}

	/// Verifies the warp sync proof starting at the given set id and with the given authorities.
	/// Verification stops when either the proof is exhausted or finality for the target header can
	/// be proven. If the proof is valid the new set id and authorities is returned.
	fn verify(
		&self,
		set_id: SetId,
		authorities: AuthorityList,
		hard_forks: &HardForks<Block>,
	) -> Result<(SetId, AuthorityList), Error>
	where
		NumberFor<Block>: BlockNumberOps,
	{
		// The sync protocol starts at zero and resumes subsequent proof messages at the
		// verified set ID returned by the previous message.
		let mut current_set_id = if set_id == 0 {
			hard_forks.get_new_initial_set_id().unwrap_or(set_id)
		} else {
			set_id
		};
		let mut current_authorities = authorities;
		let mut pq_activated = classify_authorities(&current_authorities)?;

		for (fragment_num, proof) in self.proofs.iter().enumerate() {
			let hash = proof.header.hash();
			let number = *proof.header.number();

			let is_target = fragment_num == self.proofs.len() - 1 && self.is_finished;

			let is_checkpoint = if let Some((set_id, list)) = hard_forks
				.get_hard_forked_authorities(&(hash, number))
				.filter(|(set_id, _)| *set_id > current_set_id)
			{
				let checkpoint_is_pq = classify_authorities(&list)?;
				if crate::authorities::downgrades_authorities(&current_authorities, &list) {
					return Err(Error::InvalidProof(
						"Post-quantum authority set cannot downgrade to legacy".to_owned(),
					));
				}
				pq_activated = checkpoint_is_pq;
				current_set_id = set_id;
				current_authorities = list.clone();
				true
			} else {
				false
			};
			{
				let activation = pq_activated.then_some(current_set_id);
				proof
					.justification
					.verify_with_activation(current_set_id, &current_authorities, activation)
					.map_err(|err| Error::InvalidProof(err.to_string()))?;

				if proof.justification.target().1 != hash {
					return Err(Error::InvalidProof(
						"Mismatch between header and justification".to_owned(),
					));
				}

				if let Some(scheduled_change) =
					find_scheduled_change_stateless::<Block>(&proof.header, !pq_activated)
				{
					if !scheduled_change.delay.is_zero() {
						return Err(Error::InvalidProof(
							"Warp proof authority set change must have zero delay".to_owned(),
						));
					}
					let next_is_pq = classify_authorities(&scheduled_change.next_authorities)?;
					if crate::authorities::downgrades_authorities(
						&current_authorities,
						&scheduled_change.next_authorities,
					) {
						return Err(Error::InvalidProof(
							"Post-quantum authority set cannot downgrade to legacy".to_owned(),
						));
					}
					pq_activated = next_is_pq;
					current_authorities = scheduled_change.next_authorities;
					current_set_id += 1;
				} else if !is_checkpoint && !is_target {
					// Only the last fragment of the last proof message is allowed to be missing the
					// authority set change.
					return Err(Error::InvalidProof(
						"Header is missing authority set change digest".to_string(),
					));
				}
			}
		}
		Ok((current_set_id, current_authorities))
	}
}

/// Implements network API for warp sync.
pub struct NetworkProvider<Block: BlockT, Backend: ClientBackend<Block>>
where
	NumberFor<Block>: BlockNumberOps,
{
	backend: Arc<Backend>,
	authority_set: SharedAuthoritySet<Block::Hash, NumberFor<Block>>,
	hard_forks: HardForks<Block>,
	retain_verified_set: bool,
	required_checkpoint: Option<(Block::Hash, NumberFor<Block>)>,
	initial_set_id: Option<SetId>,
}

/// Contains the data needed to verify a warp sync proof for hard forks
#[derive(Clone)]
pub enum HardForks<Block: BlockT> {
	/// Sets new authorities and set ID by block hash and number
	AuthoritySetHardForks {
		/// Maps block to authority list and set ID
		hard_forks: HashMap<(Block::Hash, NumberFor<Block>), (SetId, AuthorityList)>,
	},
	/// Provides new initial set ID for granpda block import
	ReinitializeSetId {
		/// New initial set ID
		new_set_id: SetId,
	},
}

impl<Block: BlockT> HardForks<Block> {
	/// Create a new instance for a given hard fork authorities
	pub fn new_hard_forked_authorities(hard_forks: Vec<AuthoritySetHardFork<Block>>) -> Self {
		HardForks::AuthoritySetHardForks {
			hard_forks: hard_forks
				.into_iter()
				.map(|fork| (fork.block, (fork.set_id, fork.authorities)))
				.collect(),
		}
	}

	/// Create a new instance for a given hard fork authorities
	pub fn new_initial_set_id(set_id: SetId) -> Self {
		HardForks::ReinitializeSetId { new_set_id: set_id }
	}

	fn get_hard_forked_authorities(
		&self,
		block: &(Block::Hash, NumberFor<Block>),
	) -> Option<(SetId, AuthorityList)> {
		if let HardForks::AuthoritySetHardForks { hard_forks } = self {
			hard_forks.get(block).cloned()
		} else {
			None
		}
	}

	fn get_new_initial_set_id(&self) -> Option<SetId> {
		if let HardForks::ReinitializeSetId { new_set_id } = self {
			Some(*new_set_id)
		} else {
			None
		}
	}

	fn authority_set_checkpoints(
		&self,
	) -> Option<&HashMap<(Block::Hash, NumberFor<Block>), (SetId, AuthorityList)>> {
		match self {
			Self::AuthoritySetHardForks { hard_forks } => Some(hard_forks),
			Self::ReinitializeSetId { .. } => None,
		}
	}
}

impl<Block: BlockT, Backend: ClientBackend<Block>> NetworkProvider<Block, Backend>
where
	NumberFor<Block>: BlockNumberOps,
{
	/// Create a new instance for a given backend and authority set.
	pub fn new(
		backend: Arc<Backend>,
		authority_set: SharedAuthoritySet<Block::Hash, NumberFor<Block>>,
		hard_forks: HardForks<Block>,
	) -> Self {
		let retain_verified_set = hard_forks.authority_set_checkpoints().is_some();
		// Any configured PQ recovery checkpoint establishes a post-quantum trust root
		// that warp sync must authenticate before accepting a target chain.
		let required_checkpoint = hard_forks.authority_set_checkpoints().and_then(|checkpoints| {
			checkpoints
				.iter()
				.filter(|(_, (_, authorities))| {
					authorities.iter().any(|(id, _)| id.scheme().is_some())
				})
				.max_by_key(|((_, number), _)| *number)
				.map(|((hash, number), _)| (*hash, *number))
		});
		NetworkProvider {
			backend,
			authority_set,
			hard_forks,
			retain_verified_set,
			required_checkpoint,
			initial_set_id: None,
		}
	}

	/// Require warp sync to authenticate a specific configured checkpoint block before
	/// advancing or completing against any remote proof.
	pub fn with_required_checkpoint(mut self, block: (Block::Hash, NumberFor<Block>)) -> Self {
		self.required_checkpoint = Some(block);
		self
	}

	/// Apply a one-time initial set ID override when warp sync starts from set 0.
	pub fn with_initial_set_id(mut self, initial_set_id: SetId) -> Self {
		self.initial_set_id = Some(initial_set_id);
		self
	}

	/// Retain the authenticated voters and set ID for importing each completed
	/// warp target, including chains that correct their historical starting set ID.
	pub fn with_verified_state_import(mut self) -> Self {
		self.retain_verified_set = true;
		self
	}

	/// SCALE encoding of the checkpoint and authority configuration proofs are verified under.
	fn trust_config_fingerprint(&self) -> Vec<u8> {
		let variant = match &self.hard_forks {
			HardForks::AuthoritySetHardForks { hard_forks } => {
				let forks = hard_forks
					.iter()
					.map(|((hash, number), set)| ((*number, *hash), set))
					.collect::<std::collections::BTreeMap<_, _>>();
				(0u8, Some(forks), None::<SetId>)
			},
			HardForks::ReinitializeSetId { new_set_id } => (1u8, None, Some(*new_set_id)),
		};
		(variant, self.required_checkpoint, self.initial_set_id).encode()
	}
}

/// Verifier state for GRANDPA warp sync.
struct VerifierState<Block: BlockT> {
	set_id: SetId,
	authorities: AuthorityList,
	next_proof_context: Block::Hash,
}

/// Verifier implementation for GRANDPA warp sync.
struct GrandpaVerifier<Block: BlockT, Backend: ClientBackend<Block>>
where
	NumberFor<Block>: BlockNumberOps,
{
	state: VerifierState<Block>,
	backend: Arc<Backend>,
	authority_set: SharedAuthoritySet<Block::Hash, NumberFor<Block>>,
	hard_forks: HardForks<Block>,
	retain_verified_set: bool,
	required_checkpoint: Option<(Block::Hash, NumberFor<Block>)>,
	checkpoint_verified: bool,
	eras_synced: u64,
	/// Fingerprint of the checkpoint and authority configuration this verifier uses.
	trust_config: Vec<u8>,
}

impl<Block: BlockT, Backend: ClientBackend<Block>> GrandpaVerifier<Block, Backend>
where
	NumberFor<Block>: BlockNumberOps,
{
	fn verify_encoded_proof(
		&mut self,
		proof: &EncodedProof,
	) -> Result<
		(
			SetId,
			AuthorityList,
			Block::Header,
			Vec<(Block::Header, Justifications)>,
			bool,
		),
		Box<dyn std::error::Error + Send + Sync>,
	> {
		let EncodedProof(proof) = proof;
		let proof = WarpSyncProof::<Block>::decode_with_legacy(proof)
			.map_err(|e| format!("Proof decoding error: {:?}", e))?;
		let last_header = proof
			.proofs
			.last()
			.map(|p| p.header.clone())
			.ok_or_else(|| "Empty proof".to_string())?;

		if let Some((req_hash, req_number)) = self.required_checkpoint {
			let contains_required = proof
				.proofs
				.iter()
				.any(|p| p.header.hash() == req_hash && *p.header.number() == req_number);
			let continues_verified = self.checkpoint_verified &&
				proof.proofs.first().is_some_and(|p| *p.header.number() > req_number);
			if !contains_required && !continues_verified {
				return Err(Box::new(Error::InvalidProof(
					"Warp sync proof omitted required configured checkpoint".to_owned(),
				)));
			}
		}

		let (current_set_id, current_authorities) =
			(self.state.set_id, self.state.authorities.clone());

		let (next_set_id, next_authorities) = proof
			.verify(current_set_id, current_authorities, &self.hard_forks)
			.map_err(Box::new)?;

		if proof.is_finished && self.retain_verified_set {
			crate::aux_schema::write_warp_sync_authority_set(
				&*self.backend,
				last_header.hash(),
				next_set_id,
				&next_authorities,
				&self.trust_config,
			)
			.map_err(Box::new)?;
			self.authority_set.set_warp_sync_authority_set(
				last_header.hash(),
				next_set_id,
				next_authorities.clone(),
			);
		}
		if self.required_checkpoint.is_some() {
			self.checkpoint_verified = !proof.is_finished;
		}

		self.state = VerifierState {
			set_id: next_set_id,
			authorities: next_authorities.clone(),
			next_proof_context: last_header.hash(),
		};

		// Track eras synced
		self.eras_synced += proof.proofs.len() as u64;

		let justifications = proof
			.proofs
			.into_iter()
			.map(|p| {
				let justifications = Justifications::new(vec![(
					GRANDPA_ENGINE_ID,
					p.justification.encode_with_legacy(),
				)]);
				(p.header, justifications)
			})
			.collect::<Vec<_>>();

		Ok((next_set_id, next_authorities, last_header, justifications, proof.is_finished))
	}
}

impl<Block: BlockT, Backend: ClientBackend<Block>> Verifier<Block>
	for GrandpaVerifier<Block, Backend>
where
	NumberFor<Block>: BlockNumberOps,
{
	fn verify(
		&mut self,
		proof: &EncodedProof,
	) -> Result<VerificationResult<Block>, Box<dyn std::error::Error + Send + Sync>> {
		let (_, _, last_header, justifications, is_finished) = self.verify_encoded_proof(proof)?;

		if is_finished {
			Ok(VerificationResult::Complete(last_header, justifications))
		} else {
			Ok(VerificationResult::Partial(justifications))
		}
	}

	fn next_proof_context(&self) -> Block::Hash {
		self.state.next_proof_context
	}

	fn status(&self) -> Option<String> {
		Some(format!("{} eras synced", self.eras_synced))
	}
}

impl<Block: BlockT, Backend: ClientBackend<Block> + 'static> WarpSyncProvider<Block>
	for NetworkProvider<Block, Backend>
where
	NumberFor<Block>: BlockNumberOps,
{
	fn generate(
		&self,
		start: Block::Hash,
	) -> Result<EncodedProof, Box<dyn std::error::Error + Send + Sync>> {
		let proof = WarpSyncProof::<Block>::generate(
			&*self.backend,
			start,
			&self.authority_set.authority_set_changes(),
			&self.hard_forks,
		)
		.map_err(Box::new)?;
		Ok(EncodedProof(proof.encode_with_legacy()))
	}

	fn create_verifier(&self) -> Box<dyn Verifier<Block>> {
		let authority_set = self.authority_set.inner();
		let genesis_hash = self.backend.blockchain().info().genesis_hash;
		let initial_set_id = if authority_set.set_id == 0 {
			self.initial_set_id.unwrap_or(0)
		} else {
			authority_set.set_id
		};
		Box::new(GrandpaVerifier {
			state: VerifierState {
				set_id: initial_set_id,
				authorities: authority_set.current_authorities.clone(),
				next_proof_context: genesis_hash,
			},
			backend: self.backend.clone(),
			authority_set: self.authority_set.clone(),
			hard_forks: self.hard_forks.clone(),
			retain_verified_set: self.retain_verified_set,
			required_checkpoint: self.required_checkpoint,
			checkpoint_verified: false,
			eras_synced: 0,
			trust_config: self.trust_config_fingerprint(),
		})
	}

	fn resumed_download_matches_trust_config(&self) -> bool {
		// Only a provider that persists the verified set records its configuration.
		!self.retain_verified_set ||
			crate::aux_schema::warp_sync_trust_config_matches::<Block::Hash, _>(
				&*self.backend,
				&self.trust_config_fingerprint(),
			)
			.unwrap_or(false)
	}
}

#[cfg(test)]
pub(crate) mod tests {
	use super::{Error, HardForks, NetworkProvider, WarpSyncProof};
	use crate::{
		find_scheduled_change, AuthoritySet, AuthoritySetChanges, AuthoritySetHardFork,
		GrandpaJustification, SharedAuthoritySet,
	};
	use codec::Encode;
	use rand::prelude::*;
	use sc_block_builder::BlockBuilderBuilder;
	use sc_network_sync::strategy::warp::{EncodedProof, VerificationResult, WarpSyncProvider};
	use sp_blockchain::HeaderBackend;
	use sp_consensus::BlockOrigin;
	use sp_consensus_grandpa::{AuthorityList, SetId, GRANDPA_ENGINE_ID};
	use sp_keyring::Ed25519Keyring;
	use sp_runtime::traits::{Block as BlockT, Header as _};
	use std::sync::Arc;
	use substrate_test_runtime_client::{
		runtime::Block, Backend as TestBackend, BlockBuilderExt, ClientBlockImportExt, ClientExt,
		DefaultTestClientBuilderExt, TestClientBuilder, TestClientBuilderExt,
	};

	type BlockHash = <Block as BlockT>::Hash;

	pub(crate) fn sign_for_set(
		header: &substrate_test_runtime_client::runtime::Header,
		set_id: SetId,
		keyring: Ed25519Keyring,
	) -> GrandpaJustification<Block> {
		let precommit = finality_grandpa::Precommit::new(header.hash(), *header.number());
		let msg = finality_grandpa::Message::Precommit(precommit.clone());
		let payload = sp_consensus_grandpa::localized_payload(1, set_id, &msg);
		sp_consensus_grandpa::GrandpaJustification {
			round: 1,
			commit: finality_grandpa::Commit {
				target_hash: header.hash(),
				target_number: *header.number(),
				precommits: vec![finality_grandpa::SignedPrecommit {
					precommit,
					signature: keyring.sign(&payload).into(),
					id: keyring.public().into(),
				}],
			},
			votes_ancestries: Vec::new(),
		}
		.into()
	}

	struct TestCheckpoint {
		set_id: SetId,
		block: (BlockHash, u64),
		authorities: AuthorityList,
	}

	impl TestCheckpoint {
		fn hard_fork(&self) -> AuthoritySetHardFork<Block> {
			AuthoritySetHardFork {
				set_id: self.set_id,
				block: self.block,
				authorities: self.authorities.clone(),
				last_finalized: None,
			}
		}
	}

	struct TestChain {
		backend: Arc<TestBackend>,
		genesis_hash: BlockHash,
		genesis_authorities: AuthorityList,
		expected_set_id: SetId,
		expected_authorities: AuthorityList,
		change_records: Vec<(SetId, u64)>,
		scheduled_checkpoint: TestCheckpoint,
		offchain_checkpoint: TestCheckpoint,
	}

	impl TestChain {
		fn authority_set_changes(&self) -> AuthoritySetChanges<u64> {
			AuthoritySetChanges::from(self.change_records.clone())
		}

		fn incomplete_authority_set_changes(&self) -> AuthoritySetChanges<u64> {
			// Model a node that warp-synced to the checkpoint and therefore has no historical
			// prefix, while retaining the bad lower-set record seen on the affected chain.
			let mut changes = self
				.change_records
				.iter()
				.cloned()
				.filter(|(set_id, _)| *set_id >= self.offchain_checkpoint.set_id)
				.collect::<Vec<_>>();
			changes.push((0, self.offchain_checkpoint.block.1));
			changes.sort_unstable_by_key(|(_, block)| *block);
			AuthoritySetChanges::from(changes)
		}

		fn verify(
			&self,
			proof: &WarpSyncProof<Block>,
			hard_forks: &HardForks<Block>,
		) -> (SetId, AuthorityList) {
			proof.verify(0, self.genesis_authorities.clone(), hard_forks).unwrap()
		}
	}

	fn test_chain() -> TestChain {
		test_chain_with_initial_set_id(0)
	}

	fn test_chain_with_initial_set_id(initial_set_id: SetId) -> TestChain {
		let mut rng = rand::rngs::StdRng::from_seed([0; 32]);
		let builder = TestClientBuilder::new();
		let backend = builder.backend();
		let client = Arc::new(builder.build());

		let available_authorities = Ed25519Keyring::iter().collect::<Vec<_>>();
		let genesis_authorities = vec![(Ed25519Keyring::Alice.public().into(), 1)];

		let mut current_authorities = vec![Ed25519Keyring::Alice];
		let mut current_set_id = initial_set_id;
		let mut authority_set_changes = Vec::new();
		let mut scheduled_checkpoint = None;
		let mut offchain_checkpoint = None;

		for n in 1..=100 {
			let mut builder = BlockBuilderBuilder::new(&*client)
				.on_parent_block(client.chain_info().best_hash)
				.with_parent_block_number(client.chain_info().best_number)
				.build()
				.unwrap();
			let mut new_authorities = None;

			// we will trigger an authority set change every 10 blocks
			if n != 0 && n % 10 == 0 {
				// pick next authorities and add digest for the set change
				let n_authorities = rng.gen_range(1..available_authorities.len());
				let next_authorities = available_authorities
					.choose_multiple(&mut rng, n_authorities)
					.cloned()
					.collect::<Vec<_>>();

				new_authorities = Some(next_authorities.clone());

				let next_authorities = next_authorities
					.iter()
					.map(|keyring| (keyring.public().into(), 1))
					.collect::<Vec<_>>();

				let digest = sp_runtime::generic::DigestItem::Consensus(
					sp_consensus_grandpa::GRANDPA_ENGINE_ID,
					sp_consensus_grandpa::ConsensusLog::ScheduledChange(
						sp_consensus_grandpa::ScheduledChange { delay: 0u64, next_authorities },
					)
					.encode(),
				);

				builder.push_deposit_log_digest_item(digest).unwrap();
			}

			let block = builder.build().unwrap().block;

			futures::executor::block_on(client.import(BlockOrigin::Own, block)).unwrap();

			if new_authorities.is_some() || n == 55 {
				// Generate a justification for every recorded change and for a hard-fork checkpoint
				// that deliberately has no runtime change digest.
				let (target_hash, target_number) = {
					let info = client.info();
					(info.best_hash, info.best_number)
				};

				let mut precommits = Vec::new();
				for keyring in &current_authorities {
					let precommit = finality_grandpa::Precommit { target_hash, target_number };

					let msg = finality_grandpa::Message::Precommit(precommit.clone());
					let encoded = sp_consensus_grandpa::localized_payload(42, current_set_id, &msg);
					let signature = keyring.sign(&encoded[..]).into();

					let precommit = finality_grandpa::SignedPrecommit {
						precommit,
						signature,
						id: keyring.public().into(),
					};

					precommits.push(precommit);
				}

				let commit = finality_grandpa::Commit { target_hash, target_number, precommits };

				let justification = GrandpaJustification::from_commit(&client, 42, commit).unwrap();

				if n == 50 {
					scheduled_checkpoint = Some(TestCheckpoint {
						set_id: current_set_id,
						block: (target_hash, target_number),
						authorities: current_authorities
							.iter()
							.map(|keyring| (keyring.public().into(), 1))
							.collect(),
					});
				}
				if n == 55 {
					offchain_checkpoint = Some(TestCheckpoint {
						set_id: current_set_id,
						block: (target_hash, target_number),
						authorities: current_authorities
							.iter()
							.map(|keyring| (keyring.public().into(), 1))
							.collect(),
					});
				}

				client
					.finalize_block(target_hash, Some((GRANDPA_ENGINE_ID, justification.encode())))
					.unwrap();
			}

			if let Some(new_authorities) = new_authorities {
				authority_set_changes.push((current_set_id, n));

				current_set_id += 1;
				current_authorities = new_authorities;
			}
		}

		let genesis_hash = client.hash(0).unwrap().unwrap();
		let expected_authorities =
			current_authorities.iter().map(|keyring| (keyring.public().into(), 1)).collect();

		TestChain {
			backend,
			genesis_hash,
			genesis_authorities,
			expected_set_id: current_set_id,
			expected_authorities,
			change_records: authority_set_changes,
			scheduled_checkpoint: scheduled_checkpoint
				.expect("block 50 is an authority-set transition"),
			offchain_checkpoint: offchain_checkpoint
				.expect("block 55 is a justified off-chain checkpoint"),
		}
	}

	#[test]
	fn warp_sync_proof_generate_verify() {
		let chain = test_chain();
		let authority_set_changes = chain.authority_set_changes();

		let hard_forks = HardForks::new_hard_forked_authorities(vec![]);
		let warp_sync_proof = WarpSyncProof::generate(
			&*chain.backend,
			chain.genesis_hash,
			&authority_set_changes,
			&hard_forks,
		)
		.unwrap();
		let legacy_proof = warp_sync_proof.encode();

		// Reinitializing the starting set ID is Subtensor mainnet's existing mode. Supplying that
		// mode must not alter which proof fragments the server generates.
		let reinitialized_set_id = HardForks::new_initial_set_id(3);
		let reinitialized_proof = WarpSyncProof::generate(
			&*chain.backend,
			chain.genesis_hash,
			&authority_set_changes,
			&reinitialized_set_id,
		)
		.unwrap();
		assert_eq!(reinitialized_proof.encode(), legacy_proof);

		// verifying the proof should yield the last set id and authorities
		let (new_set_id, new_authorities) = chain.verify(&warp_sync_proof, &hard_forks);
		assert_eq!(new_set_id, chain.expected_set_id);
		assert_eq!(new_authorities, chain.expected_authorities);
	}

	// A nonzero genesis signing ID must allow fresh clients to warp through multiple rotations
	// and resume from a partially verified proof.
	// PROTECTED_REGRESSION: changes require explicit human approval.
	#[test]
	fn corrected_genesis_id_is_used_once_across_fragments_and_proof_messages() {
		let initial = 3;
		let chain = test_chain_with_initial_set_id(initial);
		assert!(matches!(
			WarpSyncProof::generate(
				&*chain.backend,
				chain.genesis_hash,
				&chain.authority_set_changes(),
				&HardForks::new_initial_set_id(initial + 1),
			),
			Err(super::Error::MissingData)
		));
		let hard_forks = HardForks::new_initial_set_id(initial);
		let proof = WarpSyncProof::generate(
			&*chain.backend,
			chain.genesis_hash,
			&chain.authority_set_changes(),
			&hard_forks,
		)
		.unwrap();
		let expected = (chain.expected_set_id, chain.expected_authorities.clone());
		assert_eq!(chain.verify(&proof, &hard_forks), expected);
		let mut first = proof;
		let tail = first.proofs.split_off(1);
		first.is_finished = false;
		let (id, voters) = chain.verify(&first, &hard_forks);
		assert_eq!(id, initial + 1);
		let last = WarpSyncProof { proofs: tail, is_finished: true };
		assert_eq!(last.verify(id, voters, &hard_forks).unwrap(), expected);
	}

	#[test]
	fn network_provider_preserves_complete_proof_authority_set() {
		let chain = test_chain();
		let hard_forks = HardForks::new_hard_forked_authorities(vec![]);
		let proof = WarpSyncProof::generate(
			&*chain.backend,
			chain.genesis_hash,
			&chain.authority_set_changes(),
			&hard_forks,
		)
		.unwrap();
		// Fresh genesis-only client with NO remote headers/state must verify cleanly (#3).
		let fresh_builder = TestClientBuilder::new();
		let fresh_backend = fresh_builder.backend();
		let _fresh_client = fresh_builder.build();
		let shared_authority_set: SharedAuthoritySet<BlockHash, u64> =
			AuthoritySet::genesis(chain.genesis_authorities.clone()).unwrap().into();
		let provider =
			NetworkProvider::new(fresh_backend, shared_authority_set.clone(), hard_forks);

		let mut verifier = provider.create_verifier();
		let VerificationResult::Complete(header, justifications) =
			verifier.verify(&EncodedProof(proof.encode())).unwrap()
		else {
			panic!("generated complete proof must verify as complete");
		};

		assert!(!justifications.is_empty());
		assert_eq!(
			shared_authority_set.warp_sync_authority_set(&header.hash()),
			Some((chain.expected_set_id, chain.expected_authorities)),
		);
	}

	#[test]
	fn corrected_starting_id_can_retain_verified_voters_for_state_import() {
		let chain = test_chain();
		let hard_forks = HardForks::new_initial_set_id(0);
		let proof = WarpSyncProof::generate(
			&*chain.backend,
			chain.genesis_hash,
			&chain.authority_set_changes(),
			&hard_forks,
		)
		.unwrap();
		let shared: SharedAuthoritySet<BlockHash, u64> =
			AuthoritySet::genesis(chain.genesis_authorities.clone()).unwrap().into();
		let provider = NetworkProvider::new(chain.backend, shared.clone(), hard_forks)
			.with_verified_state_import();
		let mut verifier = provider.create_verifier();
		let VerificationResult::Complete(header, justifications) =
			verifier.verify(&EncodedProof(proof.encode())).unwrap()
		else {
			panic!("expected a complete warp proof")
		};
		assert!(!justifications.is_empty());
		assert_eq!(
			shared.warp_sync_authority_set(&header.hash()),
			Some((chain.expected_set_id, chain.expected_authorities)),
		);
	}

	#[test]
	fn network_provider_does_not_override_reinitialized_authority_set() {
		let chain = test_chain();
		let hard_forks = HardForks::new_initial_set_id(0);
		let proof = WarpSyncProof::generate(
			&*chain.backend,
			chain.genesis_hash,
			&chain.authority_set_changes(),
			&hard_forks,
		)
		.unwrap();
		let shared_authority_set: SharedAuthoritySet<BlockHash, u64> =
			AuthoritySet::genesis(chain.genesis_authorities.clone()).unwrap().into();
		let provider =
			NetworkProvider::new(chain.backend, shared_authority_set.clone(), hard_forks);

		let mut verifier = provider.create_verifier();
		let VerificationResult::Complete(header, _) =
			verifier.verify(&EncodedProof(proof.encode())).unwrap()
		else {
			panic!("generated complete proof must verify as complete");
		};
		assert_eq!(shared_authority_set.warp_sync_authority_set(&header.hash()), None);
	}

	#[test]
	fn warp_sync_uses_scheduled_checkpoint_with_incomplete_history() {
		let chain = test_chain();
		// A trusted checkpoint replaces earlier authority-set history during both proof generation
		// and verification. This allows a chain to skip historical transitions that cannot produce
		// a valid warp fragment without changing the proof's wire format.
		let hard_fork = chain.scheduled_checkpoint.hard_fork();
		let noncanonical_hard_fork = AuthoritySetHardFork {
			set_id: 99,
			block: (Default::default(), hard_fork.block.1),
			authorities: hard_fork.authorities.clone(),
			last_finalized: None,
		};
		let future_hard_fork = AuthoritySetHardFork {
			set_id: 10,
			block: (Default::default(), 110),
			authorities: hard_fork.authorities.clone(),
			last_finalized: None,
		};
		let hard_forks = HardForks::new_hard_forked_authorities(vec![
			hard_fork,
			noncanonical_hard_fork,
			future_hard_fork,
		]);
		let authority_set_changes = chain.incomplete_authority_set_changes();
		let warp_sync_proof = WarpSyncProof::generate(
			&*chain.backend,
			chain.genesis_hash,
			&authority_set_changes,
			&hard_forks,
		)
		.unwrap();
		assert_eq!(*warp_sync_proof.proofs[0].header.number(), 50);
		assert_eq!(
			warp_sync_proof
				.proofs
				.iter()
				.filter(|proof| *proof.header.number() == 50)
				.count(),
			1,
		);

		let (new_set_id, new_authorities) = chain.verify(&warp_sync_proof, &hard_forks);
		assert_eq!(new_set_id, chain.expected_set_id);
		assert_eq!(new_authorities, chain.expected_authorities);
	}

	#[test]
	fn warp_sync_uses_latest_checkpoint_without_change_digest() {
		let chain = test_chain();
		// A real hard-fork checkpoint is defined off-chain and therefore does not need a runtime
		// scheduled-change digest. Only the latest canonical checkpoint is needed: the verifier can
		// switch directly to its configured authorities before verifying later fragments.
		let hard_forks = HardForks::new_hard_forked_authorities(vec![
			chain.scheduled_checkpoint.hard_fork(),
			chain.offchain_checkpoint.hard_fork(),
		]);
		let authority_set_changes = chain.incomplete_authority_set_changes();
		let warp_sync_proof = WarpSyncProof::generate(
			&*chain.backend,
			chain.genesis_hash,
			&authority_set_changes,
			&hard_forks,
		)
		.unwrap();
		assert_eq!(*warp_sync_proof.proofs[0].header.number(), 55);
		assert!(find_scheduled_change::<Block>(&warp_sync_proof.proofs[0].header).is_none());
		assert!(
			warp_sync_proof
				.proofs
				.last()
				.expect("proof contains the checkpoint")
				.header
				.number() >
				&55,
		);
		assert!(!warp_sync_proof.proofs.iter().any(|proof| *proof.header.number() == 50));

		let (new_set_id, new_authorities) = chain.verify(&warp_sync_proof, &hard_forks);
		assert_eq!(new_set_id, chain.expected_set_id);
		assert_eq!(new_authorities, chain.expected_authorities);
	}

	#[test]
	fn warp_sync_rejects_gapped_checkpoint_suffix() {
		let chain = test_chain();
		// A checkpoint can replace missing history before it, but not missing authority sets after
		// it. Unit tests on `AuthoritySetChanges` cover both leading and internal gaps; keep one
		// end-to-end assertion here to prove the generator maps that condition to `MissingData`.
		let expected_first_set = chain.offchain_checkpoint.set_id;
		let changes = AuthoritySetChanges::from(
			chain
				.change_records
				.iter()
				.cloned()
				.filter(|(set_id, _)| *set_id >= expected_first_set + 2)
				.collect::<Vec<_>>(),
		);
		let hard_forks =
			HardForks::new_hard_forked_authorities(vec![chain.offchain_checkpoint.hard_fork()]);
		assert!(matches!(
			WarpSyncProof::generate(&*chain.backend, chain.genesis_hash, &changes, &hard_forks,),
			Err(Error::MissingData),
		));
	}

	#[test]
	fn warp_sync_verifies_legacy_to_pq_and_pq_to_pq_and_rejects_downgrade() {
		use sp_consensus_grandpa::{
			localized_payload, AuthorityId, AuthoritySignature, ConsensusLog, ScheduledChange,
			GRANDPA_ENGINE_ID,
		};
		use sp_runtime::{Digest, DigestItem};
		use substrate_test_runtime_client::runtime::Header;
		use subtensor_pq_consensus::{ConsensusSchemeId, PqAuthoritySignature, GRANDPA_CONTEXT};

		let legacy_signer = Ed25519Keyring::Alice;
		let legacy_auths: AuthorityList = vec![(legacy_signer.public().into(), 1)];

		let pq_seed1 = [11u8; 32];
		let pq_id1 = AuthorityId::new(
			ConsensusSchemeId::MlDsa44,
			ConsensusSchemeId::MlDsa44.public_from_seed(&pq_seed1).unwrap(),
		)
		.unwrap();
		let pq_auths1: AuthorityList = vec![(pq_id1.clone(), 1)];

		let pq_seed2 = [22u8; 32];
		let pq_id2 = AuthorityId::new(
			ConsensusSchemeId::MlDsa65,
			ConsensusSchemeId::MlDsa65.public_from_seed(&pq_seed2).unwrap(),
		)
		.unwrap();
		let pq_auths2: AuthorityList = vec![(pq_id2.clone(), 1)];

		let make_header = |number: u64, next: Option<AuthorityList>| {
			let mut digest = Digest::default();
			if let Some(next_authorities) = next {
				digest.push(DigestItem::Consensus(
					GRANDPA_ENGINE_ID,
					ConsensusLog::<u64>::ScheduledChange(ScheduledChange {
						next_authorities,
						delay: 0,
					})
					.encode(),
				));
			}
			Header::new(number, Default::default(), Default::default(), Default::default(), digest)
		};

		let sign_legacy = |header: &Header, set_id: SetId| -> GrandpaJustification<Block> {
			let precommit = finality_grandpa::Precommit::new(header.hash(), *header.number());
			let msg = finality_grandpa::Message::Precommit(precommit.clone());
			let payload = localized_payload(1, set_id, &msg);
			let sig = legacy_signer.sign(&payload);
			sp_consensus_grandpa::GrandpaJustification {
				round: 1,
				commit: finality_grandpa::Commit {
					target_hash: header.hash(),
					target_number: *header.number(),
					precommits: vec![finality_grandpa::SignedPrecommit {
						precommit,
						signature: sig.into(),
						id: legacy_signer.public().into(),
					}],
				},
				votes_ancestries: vec![],
			}
			.into()
		};

		let sign_pq = |header: &Header,
		               set_id: SetId,
		               scheme: ConsensusSchemeId,
		               seed: &[u8],
		               id: &AuthorityId|
		 -> GrandpaJustification<Block> {
			let precommit = finality_grandpa::Precommit::new(header.hash(), *header.number());
			let msg = finality_grandpa::Message::Precommit(precommit.clone());
			let payload = localized_payload(1, set_id, &msg);
			let sig = scheme.sign(seed, &payload, GRANDPA_CONTEXT, None).unwrap();
			sp_consensus_grandpa::GrandpaJustification {
				round: 1,
				commit: finality_grandpa::Commit {
					target_hash: header.hash(),
					target_number: *header.number(),
					precommits: vec![finality_grandpa::SignedPrecommit {
						precommit,
						signature: AuthoritySignature::Ml(
							PqAuthoritySignature::new(scheme, sig).unwrap(),
						),
						id: id.clone(),
					}],
				},
				votes_ancestries: vec![],
			}
			.into()
		};

		// Fragment 1: Legacy (set 0) hands off to PQ1 (ML-DSA-44).
		let h1 = make_header(10, Some(pq_auths1.clone()));
		let j1 = sign_legacy(&h1, 0);
		// Fragment 2: PQ1 (set 1) hands off to PQ2 (ML-DSA-65).
		let h2 = make_header(20, Some(pq_auths2.clone()));
		let j2 = sign_pq(&h2, 1, ConsensusSchemeId::MlDsa44, &pq_seed1, &pq_id1);
		// Fragment 3: PQ2 (set 2) finalizes tip without change digest.
		let h3 = make_header(30, None);
		let j3 = sign_pq(&h3, 2, ConsensusSchemeId::MlDsa65, &pq_seed2, &pq_id2);

		let hard_forks = HardForks::new_hard_forked_authorities(vec![]);
		let proof = WarpSyncProof::<Block> {
			proofs: vec![
				super::WarpSyncFragment { header: h1.clone(), justification: j1.clone() },
				super::WarpSyncFragment { header: h2.clone(), justification: j2.clone() },
				super::WarpSyncFragment { header: h3, justification: j3 },
			],
			is_finished: true,
		};
		let (final_set, final_auths) = proof
			.verify(0, legacy_auths.clone(), &hard_forks)
			.expect("legacy->PQ->PQ verifies");
		assert_eq!(final_set, 2);
		assert_eq!(final_auths, pq_auths2);

		// PQ -> Legacy downgrade must be rejected (#5).
		let h_downgrade = make_header(25, Some(legacy_auths.clone()));
		let j_downgrade = sign_pq(&h_downgrade, 1, ConsensusSchemeId::MlDsa44, &pq_seed1, &pq_id1);
		let downgrade_proof = WarpSyncProof::<Block> {
			proofs: vec![
				super::WarpSyncFragment { header: h1, justification: j1 },
				super::WarpSyncFragment { header: h_downgrade, justification: j_downgrade },
			],
			is_finished: true,
		};
		assert!(downgrade_proof.verify(0, legacy_auths, &hard_forks).is_err());
	}

	// PROTECTED_REGRESSION: warp sync must reject any proof chain that omits a configured
	// PQ recovery checkpoint (both complete and partial pre-checkpoint responses) while
	// accepting single-message and multi-message proofs that authenticate it; changes require
	// explicit human approval.
	#[test]
	fn warp_sync_rejects_chain_omitting_required_pq_checkpoint() {
		use sc_network_test::Header;
		use sp_consensus_grandpa::{AuthorityId, AuthoritySignature, GRANDPA_ENGINE_ID};
		use subtensor_pq_consensus::{ConsensusSchemeId, PqAuthoritySignature, GRANDPA_CONTEXT};

		let alice = Ed25519Keyring::Alice;
		let legacy_auths: AuthorityList = vec![(alice.public().into(), 1)];
		let pq_seed1 = [0x61u8; 32];
		let pq_pub1 = ConsensusSchemeId::MlDsa44.public_from_seed(&pq_seed1).unwrap();
		let pq_id1 = AuthorityId::new(ConsensusSchemeId::MlDsa44, pq_pub1).unwrap();
		let pq_auths1: AuthorityList = vec![(pq_id1.clone(), 1)];

		let pq_seed2 = [0x62u8; 32];
		let pq_pub2 = ConsensusSchemeId::MlDsa65.public_from_seed(&pq_seed2).unwrap();
		let pq_id2 = AuthorityId::new(ConsensusSchemeId::MlDsa65, pq_pub2).unwrap();
		let pq_auths2: AuthorityList = vec![(pq_id2.clone(), 1)];

		let make_header = |number: u64, next: Option<AuthorityList>| {
			let mut digest = sp_runtime::Digest::default();
			if let Some(next_authorities) = next {
				digest.push(sp_runtime::generic::DigestItem::Consensus(
					GRANDPA_ENGINE_ID,
					sp_consensus_grandpa::ConsensusLog::ScheduledChange(
						sp_consensus_grandpa::ScheduledChange { delay: 0u64, next_authorities },
					)
					.encode(),
				));
			}
			Header::new(number, Default::default(), Default::default(), Default::default(), digest)
		};
		let sign_legacy = |header: &Header, set_id: SetId| -> GrandpaJustification<Block> {
			let precommit =
				finality_grandpa::Precommit { target_hash: header.hash(), target_number: *header.number() };
			let msg = finality_grandpa::Message::Precommit(precommit.clone());
			let encoded = sp_consensus_grandpa::localized_payload(1, set_id, &msg);
			sp_consensus_grandpa::GrandpaJustification {
				round: 1,
				commit: finality_grandpa::Commit {
					target_hash: header.hash(),
					target_number: *header.number(),
					precommits: vec![finality_grandpa::SignedPrecommit {
						precommit,
						signature: alice.sign(&encoded).into(),
						id: alice.public().into(),
					}],
				},
				votes_ancestries: vec![],
			}
			.into()
		};
		let sign_pq = |header: &Header,
		               set_id: SetId,
		               scheme: ConsensusSchemeId,
		               seed: &[u8],
		               id: &AuthorityId|
		 -> GrandpaJustification<Block> {
			let precommit =
				finality_grandpa::Precommit { target_hash: header.hash(), target_number: *header.number() };
			let msg = finality_grandpa::Message::Precommit(precommit.clone());
			let encoded = sp_consensus_grandpa::localized_payload(1, set_id, &msg);
			let sig = scheme.sign(seed, &encoded, GRANDPA_CONTEXT, None).unwrap();
			sp_consensus_grandpa::GrandpaJustification {
				round: 1,
				commit: finality_grandpa::Commit {
					target_hash: header.hash(),
					target_number: *header.number(),
					precommits: vec![finality_grandpa::SignedPrecommit {
						precommit,
						signature: AuthoritySignature::Ml(
							PqAuthoritySignature::new(scheme, sig).unwrap(),
						),
						id: id.clone(),
					}],
				},
				votes_ancestries: vec![],
			}
			.into()
		};

		let cp_header = make_header(50, None);
		let cp_just = sign_pq(&cp_header, 5, ConsensusSchemeId::MlDsa44, &pq_seed1, &pq_id1);
		let cp_hard_fork = AuthoritySetHardFork {
			set_id: 5,
			block: (cp_header.hash(), cp_header.number),
			authorities: pq_auths1.clone(),
			last_finalized: None,
		};

		let builder = TestClientBuilder::new();
		let backend = builder.backend();
		let authority_set: SharedAuthoritySet<BlockHash, u64> =
			AuthoritySet::genesis(legacy_auths.clone()).unwrap().into();
		let provider = NetworkProvider::new(
			backend,
			authority_set.clone(),
			HardForks::new_hard_forked_authorities(vec![cp_hard_fork]),
		)
		.with_verified_state_import();
		let mut verifier = provider.create_verifier();

		// 1. A classical chain omitting the PQ checkpoint must be rejected even if complete.
		let classical_tip = make_header(40, None);
		let classical_complete = EncodedProof(
			WarpSyncProof::<Block> {
				proofs: vec![super::WarpSyncFragment {
					header: classical_tip.clone(),
					justification: sign_legacy(&classical_tip, 0),
				}],
				is_finished: true,
			}
			.encode_with_legacy(),
		);
		assert!(verifier.verify(&classical_complete).is_err());

		// 2. A pre-checkpoint classical partial proof must also be rejected so a malicious
		//    peer cannot steer warp sync onto a forged classical fork.
		let classical_change = make_header(20, Some(legacy_auths.clone()));
		let classical_partial = EncodedProof(
			WarpSyncProof::<Block> {
				proofs: vec![super::WarpSyncFragment {
					header: classical_change.clone(),
					justification: sign_legacy(&classical_change, 0),
				}],
				is_finished: false,
			}
			.encode_with_legacy(),
		);
		assert!(verifier.verify(&classical_partial).is_err());

		// 3. Multi-message proof authenticating the PQ checkpoint in message 1 and finishing
		//    with a PQ->PQ handoff in message 2 succeeds.
		let h_rot = make_header(60, Some(pq_auths2.clone()));
		let j_rot = sign_pq(&h_rot, 5, ConsensusSchemeId::MlDsa44, &pq_seed1, &pq_id1);
		let msg1 = EncodedProof(
			WarpSyncProof::<Block> {
				proofs: vec![
					super::WarpSyncFragment { header: cp_header, justification: cp_just },
					super::WarpSyncFragment { header: h_rot.clone(), justification: j_rot },
				],
				is_finished: false,
			}
			.encode_with_legacy(),
		);
		let VerificationResult::Partial(msg1_justifications) =
			verifier.verify(&msg1).expect("checkpoint partial succeeds")
		else {
			panic!("expected Partial result");
		};
		assert_eq!(msg1_justifications.len(), 2);
		assert_eq!(verifier.next_proof_context(), h_rot.hash());

		let h_tip = make_header(70, None);
		let j_tip = sign_pq(&h_tip, 6, ConsensusSchemeId::MlDsa65, &pq_seed2, &pq_id2);
		let msg2 = EncodedProof(
			WarpSyncProof::<Block> {
				proofs: vec![super::WarpSyncFragment { header: h_tip.clone(), justification: j_tip }],
				is_finished: true,
			}
			.encode_with_legacy(),
		);
		let VerificationResult::Complete(final_header, msg2_justifications) =
			verifier.verify(&msg2).expect("post-checkpoint completion succeeds")
		else {
			panic!("expected Complete result");
		};
		assert_eq!(msg2_justifications.len(), 1);
		assert_eq!(final_header.hash(), h_tip.hash());
		assert_eq!(authority_set.warp_sync_authority_set(&final_header.hash()), Some((6, pq_auths2)));
	}

	#[test]
	fn warp_sync_proof_hard_fork_must_advance_set_and_be_verified() {
		use super::WarpSyncFragment;
		use sp_runtime::traits::Header as _;
		use substrate_test_runtime_client::runtime::{Block, Header};

		let alice = Ed25519Keyring::Alice;
		let authorities: AuthorityList = vec![(alice.public().into(), 1)];

		let header = Header::new(
			1,
			Default::default(),
			Default::default(),
			Default::default(),
			Default::default(),
		);
		let empty_justification: GrandpaJustification<Block> =
			sp_consensus_grandpa::GrandpaJustification {
				round: 1,
				commit: finality_grandpa::Commit {
					target_hash: header.hash(),
					target_number: 1,
					precommits: Vec::new(),
				},
				votes_ancestries: Vec::new(),
			}
			.into();
		let hard_forks = HardForks::new_hard_forked_authorities(vec![AuthoritySetHardFork {
			set_id: 5,
			block: (header.hash(), 1),
			authorities: authorities.clone(),
			last_finalized: None,
		}]);

		// Subtensor verifies checkpoint justifications unconditionally; empty justifications fail.
		assert!(WarpSyncProof::<Block> {
			proofs: vec![WarpSyncFragment {
				header: header.clone(),
				justification: empty_justification,
			}],
			is_finished: false,
		}
		.verify(2, authorities.clone(), &hard_forks)
		.is_err());

		let signed_5 = sign_for_set(&header, 5, alice);
		let proof = |is_finished| WarpSyncProof::<Block> {
			proofs: vec![WarpSyncFragment {
				header: header.clone(),
				justification: signed_5.clone(),
			}],
			is_finished,
		};

		assert_eq!(
			proof(false).verify(2, authorities.clone(), &hard_forks).unwrap(),
			(5, authorities.clone())
		);
		// Hard fork must strictly advance set_id; replaying at set 5 or rolling back from 9 fails.
		assert!(proof(false).verify(5, authorities.clone(), &hard_forks).is_err());
		assert!(proof(false).verify(9, authorities.clone(), &hard_forks).is_err());

		// Consecutive hard forks apply in order, but not replayed in reverse.
		let next = Header::new(
			2,
			Default::default(),
			Default::default(),
			header.hash(),
			Default::default(),
		);
		let signed_6 = sign_for_set(&next, 6, alice);
		let hard_forks = HardForks::new_hard_forked_authorities(vec![
			AuthoritySetHardFork {
				set_id: 5,
				block: (header.hash(), 1),
				authorities: authorities.clone(),
				last_finalized: None,
			},
			AuthoritySetHardFork {
				set_id: 6,
				block: (next.hash(), 2),
				authorities: authorities.clone(),
				last_finalized: None,
			},
		]);
		let proof_in_order = WarpSyncProof::<Block> {
			proofs: vec![
				WarpSyncFragment { header: header.clone(), justification: signed_5.clone() },
				WarpSyncFragment { header: next.clone(), justification: signed_6.clone() },
			],
			is_finished: false,
		};
		assert_eq!(
			proof_in_order.verify(2, authorities.clone(), &hard_forks).unwrap(),
			(6, authorities.clone())
		);
		let proof_reversed = WarpSyncProof::<Block> {
			proofs: vec![
				WarpSyncFragment { header: next, justification: signed_6 },
				WarpSyncFragment { header, justification: signed_5 },
			],
			is_finished: false,
		};
		assert!(proof_reversed.verify(2, authorities.clone(), &hard_forks).is_err());
	}

	#[test]
	fn warp_sync_create_verifier_enforces_required_pq_checkpoint_and_initial_set_id() {
		let chain = test_chain_with_initial_set_id(3);
		let hard_forks = HardForks::new_initial_set_id(3);
		let proof = WarpSyncProof::generate(
			&*chain.backend,
			chain.genesis_hash,
			&chain.authority_set_changes(),
			&hard_forks,
		)
		.unwrap();

		let fresh_builder = TestClientBuilder::new();
		let fresh_backend = fresh_builder.backend();
		let _fresh_client = fresh_builder.build();
		let shared: SharedAuthoritySet<BlockHash, u64> =
			AuthoritySet::genesis(chain.genesis_authorities.clone()).unwrap().into();
		let provider = NetworkProvider::new(fresh_backend.clone(), shared.clone(), hard_forks)
			.with_initial_set_id(3)
			.with_verified_state_import();

		let mut verifier = provider.create_verifier();
		let VerificationResult::Complete(header, justifications) = verifier
			.verify(&EncodedProof(proof.encode_with_legacy()))
			.expect("verifier accepts complete proof with initial set id")
		else {
			panic!("expected Complete verification result");
		};
		assert!(!justifications.is_empty());
		assert_eq!(
			shared.warp_sync_authority_set(&header.hash()),
			Some((chain.expected_set_id, chain.expected_authorities.clone())),
		);

		// Explicitly configuring `required_checkpoint = Some(...)` rejects proofs omitting it
		// and accepts proofs that authenticate the configured checkpoint.
		let checkpoint = chain.scheduled_checkpoint.hard_fork();
		let cp_block = checkpoint.block;
		let cp_hard_forks = HardForks::new_hard_forked_authorities(vec![checkpoint]);
		let cp_proof = WarpSyncProof::generate(
			&*chain.backend,
			chain.genesis_hash,
			&chain.incomplete_authority_set_changes(),
			&cp_hard_forks,
		)
		.unwrap();
		let truncated_without_cp = WarpSyncProof::<Block> {
			proofs: proof
				.proofs
				.iter()
				.take_while(|frag| *frag.header.number() < cp_block.1)
				.map(|frag| super::WarpSyncFragment {
					header: frag.header.clone(),
					justification: frag.justification.clone(),
				})
				.collect(),
			is_finished: true,
		};
		let cp_shared: SharedAuthoritySet<BlockHash, u64> =
			AuthoritySet::genesis(chain.genesis_authorities.clone()).unwrap().into();
		let cp_provider = NetworkProvider::new(fresh_backend, cp_shared.clone(), cp_hard_forks)
			.with_initial_set_id(3)
			.with_required_checkpoint(cp_block)
			.with_verified_state_import();

		let mut cp_verifier = cp_provider.create_verifier();
		assert!(cp_verifier
			.verify(&EncodedProof(truncated_without_cp.encode_with_legacy()))
			.is_err());
		let VerificationResult::Complete(cp_final_header, cp_justifications) = cp_verifier
			.verify(&EncodedProof(cp_proof.encode_with_legacy()))
			.expect("verifier accepts proof authenticating required checkpoint")
		else {
			panic!("expected Complete verification result");
		};
		assert!(!cp_justifications.is_empty());
		assert_eq!(
			cp_shared.warp_sync_authority_set(&cp_final_header.hash()),
			Some((chain.expected_set_id, chain.expected_authorities)),
		);
	}
}
