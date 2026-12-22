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

use std::{
	collections::{HashMap, HashSet},
	marker::PhantomData,
	sync::Arc,
};

use codec::{Decode, DecodeAll, Encode};
use finality_grandpa::{voter_set::VoterSet, Error as GrandpaError};
use sp_blockchain::{Error as ClientError, HeaderBackend};
use sp_consensus_grandpa::AuthorityId;
use sp_runtime::traits::{Block as BlockT, Header as HeaderT, NumberFor};

use crate::{AuthorityList, Commit, Error};

#[cfg(test)]
#[path = "legacy_justification_tests.rs"]
mod legacy_justification_tests;

/// A GRANDPA justification for block finality, it includes a commit message and
/// an ancestry proof including all headers routing all precommit target blocks
/// to the commit target block. Due to the current voting strategy the precommit
/// targets should be the same as the commit target, since honest voters don't
/// vote past authority set change blocks.
///
/// This is meant to be stored in the db and passed around the network to other
/// nodes, and are used by syncing nodes to prove authority set handoffs.
#[derive(Clone, Encode, Decode, PartialEq, Eq, Debug)]
pub struct GrandpaJustification<Block: BlockT> {
	/// The GRANDPA justification for block finality.
	pub justification: sp_consensus_grandpa::GrandpaJustification<Block::Header>,
	_block: PhantomData<Block>,
}

impl<Block: BlockT> GrandpaJustification<Block> {
	pub(crate) fn decode_legacy_from<I: codec::Input>(input: &mut I) -> Result<Self, codec::Error> {
		#[derive(Decode)]
		struct LegacySignedPrecommit<Header: HeaderT> {
			precommit: crate::Precommit<Header>,
			signature: [u8; 64],
			id: [u8; 32],
		}
		#[derive(Decode)]
		struct LegacyCommit<Header: HeaderT> {
			target_hash: Header::Hash,
			target_number: Header::Number,
			precommits: Vec<LegacySignedPrecommit<Header>>,
		}
		#[derive(Decode)]
		struct LegacyJustification<Header: HeaderT> {
			round: u64,
			commit: LegacyCommit<Header>,
			votes_ancestries: Vec<Header>,
		}
		let legacy = LegacyJustification::<Block::Header>::decode(input)?;
		Ok(Self {
			justification: sp_consensus_grandpa::GrandpaJustification {
				round: legacy.round,
				commit: finality_grandpa::Commit {
					target_hash: legacy.commit.target_hash,
					target_number: legacy.commit.target_number,
					precommits: legacy
						.commit
						.precommits
						.into_iter()
						.map(|signed| finality_grandpa::SignedPrecommit {
							precommit: signed.precommit,
							signature: sp_core::ed25519::Signature::from_raw(signed.signature)
								.into(),
							id: AuthorityId::Legacy(signed.id),
						})
						.collect(),
				},
				votes_ancestries: legacy.votes_ancestries,
			},
			_block: PhantomData,
		})
	}

	/// Decode a GRANDPA justification in either canonical post-upgrade SCALE format or the
	/// pre-upgrade raw-32-byte legacy format.
	pub fn decode_with_legacy(bytes: &[u8]) -> Result<Self, codec::Error> {
		if let Ok(justification) = Self::decode_all(&mut &bytes[..]) {
			return Ok(justification);
		}
		let mut input = bytes;
		let justification = Self::decode_legacy_from(&mut input)?;
		if !input.is_empty() {
			return Err("trailing bytes after legacy GRANDPA justification".into());
		}
		Ok(justification)
	}

	/// Return true when every signed precommit uses a raw 32-byte legacy authority ID
	/// and a 64-byte legacy Ed25519 signature.
	pub(crate) fn is_legacy(&self) -> bool {
		self.justification.commit.precommits.iter().all(|signed| {
			signed.id.legacy_bytes().is_some()
				&& matches!(
					&signed.signature,
					sp_consensus_grandpa::AuthoritySignature::Legacy(sig)
						if AsRef::<[u8]>::as_ref(sig).len() == 64
				)
		})
	}

	/// Encode for wire and DB persistence, preserving raw 32-byte legacy IDs and 64-byte
	/// legacy signatures while pre-PQ so v498 peers and older binaries decode identically.
	pub fn encode_with_legacy(&self) -> Vec<u8> {
		#[derive(Encode)]
		struct LegacySignedPrecommit<'a, Header: HeaderT> {
			precommit: &'a crate::Precommit<Header>,
			signature: [u8; 64],
			id: [u8; 32],
		}
		#[derive(Encode)]
		struct LegacyCommit<'a, Header: HeaderT> {
			target_hash: &'a Header::Hash,
			target_number: &'a Header::Number,
			precommits: Vec<LegacySignedPrecommit<'a, Header>>,
		}
		#[derive(Encode)]
		struct LegacyJustification<'a, Header: HeaderT> {
			round: u64,
			commit: LegacyCommit<'a, Header>,
			votes_ancestries: &'a Vec<Header>,
		}

		let mut precommits = Vec::with_capacity(self.justification.commit.precommits.len());
		for signed in &self.justification.commit.precommits {
			let (Some(id), sp_consensus_grandpa::AuthoritySignature::Legacy(sig)) =
				(signed.id.legacy_bytes(), &signed.signature)
			else {
				return self.encode();
			};
			let Ok(sig_bytes) = <[u8; 64]>::try_from(AsRef::<[u8]>::as_ref(sig)) else {
				return self.encode();
			};
			precommits.push(LegacySignedPrecommit {
				precommit: &signed.precommit,
				signature: sig_bytes,
				id: *id,
			});
		}

		LegacyJustification {
			round: self.justification.round,
			commit: LegacyCommit {
				target_hash: &self.justification.commit.target_hash,
				target_number: &self.justification.commit.target_number,
				precommits,
			},
			votes_ancestries: &self.justification.votes_ancestries,
		}
		.encode()
	}

	/// Encode for aux DB persistence, preserving raw 32-byte legacy IDs and 64-byte
	/// legacy signatures while pre-PQ so older binaries can still read the database.
	pub(crate) fn encode_for_aux(&self) -> Vec<u8> {
		self.encode_with_legacy()
	}
}

impl<Block: BlockT> From<sp_consensus_grandpa::GrandpaJustification<Block::Header>>
	for GrandpaJustification<Block>
{
	fn from(justification: sp_consensus_grandpa::GrandpaJustification<Block::Header>) -> Self {
		Self { justification, _block: Default::default() }
	}
}

impl<Block: BlockT> Into<sp_consensus_grandpa::GrandpaJustification<Block::Header>>
	for GrandpaJustification<Block>
{
	fn into(self) -> sp_consensus_grandpa::GrandpaJustification<Block::Header> {
		self.justification
	}
}

impl<Block: BlockT> GrandpaJustification<Block> {
	/// Create a GRANDPA justification from the given commit. This method
	/// assumes the commit is valid and well-formed.
	pub fn from_commit<C>(
		client: &Arc<C>,
		round: u64,
		commit: Commit<Block::Header>,
	) -> Result<Self, Error>
	where
		C: HeaderBackend<Block>,
	{
		let mut votes_ancestries_hashes = HashSet::new();
		let mut votes_ancestries = Vec::new();

		let error = || {
			let msg = "invalid precommits for target commit".to_string();
			Err(Error::Client(ClientError::BadJustification(msg)))
		};

		// we pick the precommit for the lowest block as the base that
		// should serve as the root block for populating ancestry (i.e.
		// collect all headers from all precommit blocks to the base)
		let (base_hash, base_number) = match commit
			.precommits
			.iter()
			.map(|signed| &signed.precommit)
			.min_by_key(|precommit| precommit.target_number)
			.map(|precommit| (precommit.target_hash, precommit.target_number))
		{
			None => return error(),
			Some(base) => base,
		};

		for signed in commit.precommits.iter() {
			let mut current_hash = signed.precommit.target_hash;
			loop {
				if current_hash == base_hash {
					break;
				}

				match client.header(current_hash)? {
					Some(current_header) => {
						// NOTE: this should never happen as we pick the lowest block
						// as base and only traverse backwards from the other blocks
						// in the commit. but better be safe to avoid an unbound loop.
						if *current_header.number() <= base_number {
							return error();
						}

						let parent_hash = *current_header.parent_hash();
						if votes_ancestries_hashes.insert(current_hash) {
							votes_ancestries.push(current_header);
						}

						current_hash = parent_hash;
					},
					_ => return error(),
				}
			}
		}

		Ok(sp_consensus_grandpa::GrandpaJustification { round, commit, votes_ancestries }.into())
	}

	/// Decode a GRANDPA justification and validate the commit and the votes'
	/// ancestry proofs finalize the given block.
	pub fn decode_and_verify_finalizes(
		encoded: &[u8],
		finalized_target: (Block::Hash, NumberFor<Block>),
		set_id: u64,
		voters: &VoterSet<AuthorityId>,
	) -> Result<Self, ClientError>
	where
		NumberFor<Block>: finality_grandpa::BlockNumberOps,
	{
		let justification = GrandpaJustification::<Block>::decode_with_legacy(encoded)
			.map_err(|_| ClientError::JustificationDecode)?;

		if (
			justification.justification.commit.target_hash,
			justification.justification.commit.target_number,
		) != finalized_target
		{
			let msg = "invalid commit target in grandpa justification".to_string();
			Err(ClientError::BadJustification(msg))
		} else {
			justification.verify_with_voter_set(set_id, voters).map(|_| justification)
		}
	}

	/// Decode and validate with the scheme selected by the set's activation.
	pub fn decode_and_verify_finalizes_with_activation(
		encoded: &[u8],
		finalized_target: (Block::Hash, NumberFor<Block>),
		set_id: u64,
		voters: &VoterSet<AuthorityId>,
		pq_grandpa_from_set_id: Option<crate::SetId>,
	) -> Result<Self, ClientError>
	where
		NumberFor<Block>: finality_grandpa::BlockNumberOps,
	{
		let verify_candidate = |justification: Self| -> Result<Self, ClientError> {
			if (
				justification.justification.commit.target_hash,
				justification.justification.commit.target_number,
			) != finalized_target
			{
				return Err(ClientError::BadJustification(
					"invalid commit target in grandpa justification".to_string(),
				));
			}
			justification
				.verify_with_voter_set_and_activation(set_id, voters, pq_grandpa_from_set_id)
				.map(|_| justification)
		};

		let decode_legacy_exact = || -> Result<Self, codec::Error> {
			let mut input = encoded;
			let justification = Self::decode_legacy_from(&mut input)?;
			if !input.is_empty() {
				return Err("trailing bytes after legacy GRANDPA justification".into());
			}
			Ok(justification)
		};

		let canonical = Self::decode_all(&mut &encoded[..]);
		if sp_consensus_grandpa::slh_grandpa_enabled(set_id, pq_grandpa_from_set_id)
			&& voters.iter().all(|(id, _)| id.scheme().is_some())
		{
			let justification = canonical.map_err(|_| ClientError::JustificationDecode)?;
			return verify_candidate(justification);
		}

		match canonical {
			Ok(justification) => match verify_candidate(justification) {
				Ok(valid) => Ok(valid),
				Err(err) => match decode_legacy_exact() {
					Ok(legacy) => verify_candidate(legacy).or(Err(err)),
					Err(_) => Err(err),
				},
			},
			Err(_) => {
				let legacy = decode_legacy_exact().map_err(|_| ClientError::JustificationDecode)?;
				verify_candidate(legacy)
			},
		}
	}

	/// Validate with the scheme selected by the set's activation.
	pub fn verify_with_activation(
		&self,
		set_id: u64,
		authorities: &AuthorityList,
		pq_grandpa_from_set_id: Option<crate::SetId>,
	) -> Result<(), ClientError>
	where
		NumberFor<Block>: finality_grandpa::BlockNumberOps,
	{
		let voters = VoterSet::new(authorities.iter().cloned())
			.ok_or(ClientError::Consensus(sp_consensus::Error::InvalidAuthoritiesSet))?;
		self.verify_with_voter_set_and_activation(set_id, &voters, pq_grandpa_from_set_id)
	}

	/// Validate the commit and the votes' ancestry proofs.
	pub fn verify(&self, set_id: u64, authorities: &AuthorityList) -> Result<(), ClientError>
	where
		NumberFor<Block>: finality_grandpa::BlockNumberOps,
	{
		let voters = VoterSet::new(authorities.iter().cloned())
			.ok_or(ClientError::Consensus(sp_consensus::Error::InvalidAuthoritiesSet))?;

		self.verify_with_voter_set(set_id, &voters)
	}

	/// Validate the commit and the votes' ancestry proofs.
	pub(crate) fn verify_with_voter_set(
		&self,
		set_id: u64,
		voters: &VoterSet<AuthorityId>,
	) -> Result<(), ClientError>
	where
		NumberFor<Block>: finality_grandpa::BlockNumberOps,
	{
		self.verify_with_voter_set_and_activation(set_id, voters, None)
	}

	pub(crate) fn verify_with_voter_set_and_activation(
		&self,
		set_id: u64,
		voters: &VoterSet<AuthorityId>,
		pq_grandpa_from_set_id: Option<crate::SetId>,
	) -> Result<(), ClientError>
	where
		NumberFor<Block>: finality_grandpa::BlockNumberOps,
	{
		use finality_grandpa::Chain;

		let ancestry_chain = AncestryChain::<Block>::new(&self.justification.votes_ancestries);

		match finality_grandpa::validate_commit(&self.justification.commit, voters, &ancestry_chain)
		{
			Ok(ref result) if result.is_valid() => {},
			_ => {
				let msg = "invalid commit in grandpa justification".to_string();
				return Err(ClientError::BadJustification(msg));
			},
		}

		// we pick the precommit for the lowest block as the base that
		// should serve as the root block for populating ancestry (i.e.
		// collect all headers from all precommit blocks to the base)
		let base_hash = self
			.justification
			.commit
			.precommits
			.iter()
			.map(|signed| &signed.precommit)
			.min_by_key(|precommit| precommit.target_number)
			.map(|precommit| precommit.target_hash)
			.expect(
				"can only fail if precommits is empty; \
				 commit has been validated above; \
				 valid commits must include precommits; \
				 qed.",
			);

		let mut buf = Vec::new();
		let mut visited_hashes = HashSet::new();
		for signed in self.justification.commit.precommits.iter() {
			if !sp_consensus_grandpa::check_message_signature_with_activation_and_buffer(
				&finality_grandpa::Message::Precommit(signed.precommit.clone()),
				&signed.id,
				&signed.signature,
				self.justification.round,
				set_id,
				pq_grandpa_from_set_id,
				&mut buf,
			) {
				return Err(ClientError::BadJustification(
					"invalid signature for precommit in grandpa justification".to_string(),
				));
			}

			if base_hash == signed.precommit.target_hash {
				continue;
			}

			match ancestry_chain.ancestry(base_hash, signed.precommit.target_hash) {
				Ok(route) => {
					// ancestry starts from parent hash but the precommit target hash has been
					// visited
					visited_hashes.insert(signed.precommit.target_hash);
					for hash in route {
						visited_hashes.insert(hash);
					}
				},
				_ => {
					return Err(ClientError::BadJustification(
						"invalid precommit ancestry proof in grandpa justification".to_string(),
					))
				},
			}
		}

		let ancestry_hashes: HashSet<_> = self
			.justification
			.votes_ancestries
			.iter()
			.map(|h: &Block::Header| h.hash())
			.collect();

		if visited_hashes != ancestry_hashes {
			return Err(ClientError::BadJustification(
				"invalid precommit ancestries in grandpa justification with unused headers"
					.to_string(),
			));
		}

		Ok(())
	}

	/// The target block number and hash that this justifications proves finality for.
	pub fn target(&self) -> (NumberFor<Block>, Block::Hash) {
		(self.justification.commit.target_number, self.justification.commit.target_hash)
	}
}

/// A utility trait implementing `finality_grandpa::Chain` using a given set of headers.
/// This is useful when validating commits, using the given set of headers to
/// verify a valid ancestry route to the target commit block.
struct AncestryChain<Block: BlockT> {
	ancestry: HashMap<Block::Hash, Block::Header>,
}

impl<Block: BlockT> AncestryChain<Block> {
	fn new(ancestry: &[Block::Header]) -> AncestryChain<Block> {
		let ancestry: HashMap<_, _> =
			ancestry.iter().cloned().map(|h: Block::Header| (h.hash(), h)).collect();

		AncestryChain { ancestry }
	}
}

impl<Block: BlockT> finality_grandpa::Chain<Block::Hash, NumberFor<Block>> for AncestryChain<Block>
where
	NumberFor<Block>: finality_grandpa::BlockNumberOps,
{
	fn ancestry(
		&self,
		base: Block::Hash,
		block: Block::Hash,
	) -> Result<Vec<Block::Hash>, GrandpaError> {
		let mut route = Vec::new();
		let mut current_hash = block;
		loop {
			if current_hash == base {
				break;
			}
			match self.ancestry.get(&current_hash) {
				Some(current_header) => {
					current_hash = *current_header.parent_hash();
					route.push(current_hash);
				},
				_ => return Err(GrandpaError::NotDescendent),
			}
		}
		route.pop(); // remove the base

		Ok(route)
	}
}
