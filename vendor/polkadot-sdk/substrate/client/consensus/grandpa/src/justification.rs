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
			signed.id.legacy_bytes().is_some() &&
				matches!(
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

	/// Decode a GRANDPA justification from its SCALE encoding (supporting legacy raw-ID format).
	pub fn decode(encoded: &[u8]) -> Result<Self, ClientError> {
		GrandpaJustification::<Block>::decode_with_legacy(encoded)
			.map_err(|_| ClientError::JustificationDecode)
	}

	/// Decode canonical and legacy candidate representations without holding any lock.
	///
	/// Used by `import_justification` to perform decoding outside the authority-set lock while
	/// preserving the legacy colliding-ID fallback during lock-protected verification.
	pub(crate) fn decode_for_verification(
		encoded: &[u8],
	) -> Result<DecodedJustificationCandidates<Block>, ClientError> {
		let canonical = Self::decode_all(&mut &encoded[..]).ok();
		let legacy = (|| -> Result<Self, codec::Error> {
			let mut input = encoded;
			let justification = Self::decode_legacy_from(&mut input)?;
			if !input.is_empty() {
				return Err("trailing bytes after legacy GRANDPA justification".into());
			}
			Ok(justification)
		})()
		.ok();

		if canonical.is_none() && legacy.is_none() {
			return Err(ClientError::JustificationDecode);
		}
		Ok(DecodedJustificationCandidates { canonical, legacy })
	}

	/// Validate that this justification finalizes the given block and that its
	/// commit and ancestry proofs are valid for the given voter set.
	pub fn verify_finalizes(
		&self,
		finalized_target: (Block::Hash, NumberFor<Block>),
		set_id: u64,
		voters: &VoterSet<AuthorityId>,
	) -> Result<(), ClientError>
	where
		NumberFor<Block>: finality_grandpa::BlockNumberOps,
	{
		self.verify_finalizes_with_activation(finalized_target, set_id, voters, None)
	}

	/// Validate that this justification finalizes the given block with activation-aware
	/// signature verification.
	pub fn verify_finalizes_with_activation(
		&self,
		finalized_target: (Block::Hash, NumberFor<Block>),
		set_id: u64,
		voters: &VoterSet<AuthorityId>,
		pq_grandpa_from_set_id: Option<crate::SetId>,
	) -> Result<(), ClientError>
	where
		NumberFor<Block>: finality_grandpa::BlockNumberOps,
	{
		if (self.justification.commit.target_hash, self.justification.commit.target_number) !=
			finalized_target
		{
			let msg = "invalid commit target in grandpa justification".to_string();
			return Err(ClientError::BadJustification(msg));
		}

		self.verify_with_voter_set_and_activation(set_id, voters, pq_grandpa_from_set_id)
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
		let justification = Self::decode(encoded)?;
		justification.verify_finalizes(finalized_target, set_id, voters)?;
		Ok(justification)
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
		Self::decode_for_verification(encoded)?.verify_finalizes_with_activation(
			finalized_target,
			set_id,
			voters,
			pq_grandpa_from_set_id,
		)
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
		// Every voter at most twice. A round's own commit carries both votes of every
		// equivocator, so it can exceed the `total + f` that `check_compact_commit` allows for
		// gossiped commits, and both end up stored as justifications.
		let max_weight = voters.total_weight().get().saturating_mul(2);
		let mut weight = 0u64;
		let mut buf = Vec::new();
		for signed in self.justification.commit.precommits.iter() {
			let signature_result =
				sp_consensus_grandpa::check_message_signature_with_activation_and_buffer(
					&finality_grandpa::Message::Precommit(signed.precommit.clone()),
					&signed.id,
					&signed.signature,
					self.justification.round,
					set_id,
					pq_grandpa_from_set_id,
					&mut buf,
				);
			match signature_result {
				sp_consensus_grandpa::SignatureResult::Invalid => {
					return Err(ClientError::BadJustification(
						"invalid signature for precommit in grandpa justification".to_string(),
					))
				},
				sp_consensus_grandpa::SignatureResult::OutdatedSet => {
					// Like `validate_commit` before, only a commit naming a quorum of current
					// voters is outdated, anything else is bad.
					let mut named = vec![false; voters.len().get()];
					let mut weight = 0u64;
					for signed in self.justification.commit.precommits.iter() {
						let Some(voter) = voters.get(&signed.id) else { continue };
						if !std::mem::replace(&mut named[voter.position()], true) {
							weight += voter.weight().get();
							if weight >= voters.threshold().get() {
								return Err(ClientError::OutdatedJustification);
							}
						}
					}
					return Err(ClientError::BadJustification(
						"outdated precommit in grandpa justification without a quorum".to_string(),
					));
				},
				sp_consensus_grandpa::SignatureResult::Valid => {},
			}

			let Some(voter) = voters.get(&signed.id) else {
				return Err(ClientError::BadJustification(
					"precommit from unknown voter in grandpa justification".to_string(),
				));
			};
			weight = weight.saturating_add(voter.weight().get());
			if weight > max_weight {
				return Err(ClientError::BadJustification(
					"too much precommit weight in grandpa justification".to_string(),
				));
			}
		}

		// we pick the precommit for the lowest block as the base that
		// should serve as the root block for populating ancestry (i.e.
		// collect all headers from all precommit blocks to the base).
		// `validate_commit` picks the same one: all precommits are from voters.
		let Some(base_hash) = self
			.justification
			.commit
			.precommits
			.iter()
			.map(|signed| &signed.precommit)
			.min_by_key(|precommit| precommit.target_number)
			.map(|precommit| precommit.target_hash)
		else {
			return Err(ClientError::BadJustification(
				"invalid commit in grandpa justification".to_string(),
			));
		};

		let Some(ancestry_chain) = AncestryChain::<Block>::new(
			&self.justification.votes_ancestries,
			base_hash,
			self.justification
				.commit
				.precommits
				.iter()
				.map(|signed| signed.precommit.target_hash),
		) else {
			return Err(ClientError::BadJustification(
				"invalid precommit ancestry proof in grandpa justification".to_string(),
			));
		};
		// Every header in `descendants` was found in the ancestry, so this also rules out
		// duplicate and unused headers.
		if ancestry_chain.descendants.len() != self.justification.votes_ancestries.len() {
			return Err(ClientError::BadJustification(
				"invalid precommit ancestries in grandpa justification with unused headers"
					.to_string(),
			));
		}

		match finality_grandpa::validate_commit(&self.justification.commit, voters, &ancestry_chain)
		{
			Ok(ref result) if result.is_valid() => {},
			_ => {
				let msg = "invalid commit in grandpa justification".to_string();
				return Err(ClientError::BadJustification(msg));
			},
		}

		Ok(())
	}

	/// The target block number and hash that this justifications proves finality for.
	pub fn target(&self) -> (NumberFor<Block>, Block::Hash) {
		(self.justification.commit.target_number, self.justification.commit.target_hash)
	}
}

/// Decoded canonical and/or legacy representations of an encoded GRANDPA justification.
pub(crate) struct DecodedJustificationCandidates<Block: BlockT> {
	canonical: Option<GrandpaJustification<Block>>,
	legacy: Option<GrandpaJustification<Block>>,
}

impl<Block: BlockT> DecodedJustificationCandidates<Block> {
	pub(crate) fn verify_finalizes_with_activation(
		self,
		finalized_target: (Block::Hash, NumberFor<Block>),
		set_id: u64,
		voters: &VoterSet<AuthorityId>,
		pq_grandpa_from_set_id: Option<crate::SetId>,
	) -> Result<GrandpaJustification<Block>, ClientError>
	where
		NumberFor<Block>: finality_grandpa::BlockNumberOps,
	{
		let verify_candidate = |justification: GrandpaJustification<Block>| {
			justification
				.verify_finalizes_with_activation(
					finalized_target,
					set_id,
					voters,
					pq_grandpa_from_set_id,
				)
				.map(|_| justification)
		};

		if sp_consensus_grandpa::slh_grandpa_enabled(set_id, pq_grandpa_from_set_id) &&
			voters.iter().all(|(id, _)| id.scheme().is_some())
		{
			let justification = self.canonical.ok_or(ClientError::JustificationDecode)?;
			return verify_candidate(justification);
		}

		match self.canonical {
			Some(justification) => match verify_candidate(justification) {
				Ok(valid) => Ok(valid),
				Err(err) => match self.legacy {
					Some(legacy) => match verify_candidate(legacy) {
						Ok(valid) => Ok(valid),
						Err(legacy_err @ ClientError::OutdatedJustification) => Err(legacy_err),
						Err(_) => Err(err),
					},
					None => Err(err),
				},
			},
			None => {
				let legacy = self.legacy.ok_or(ClientError::JustificationDecode)?;
				verify_candidate(legacy)
			},
		}
	}
}

/// A utility trait implementing `finality_grandpa::Chain` using a given set of headers.
/// This is useful when validating commits, using the given set of headers to
/// verify a valid ancestry route to the target commit block.
struct AncestryChain<Block: BlockT> {
	ancestry: HashMap<Block::Hash, Block::Header>,
	base: Block::Hash,
	/// Every hash on the routes from the targets down to `base`, `base` excluded.
	descendants: HashSet<Block::Hash>,
}

impl<Block: BlockT> AncestryChain<Block> {
	/// Returns `None` if a target is neither `base` nor a descendant of it through `ancestry`.
	///
	/// Each header is walked at most once: a walk stops at the first hash an earlier,
	/// successful walk already reached.
	fn new(
		ancestry: &[Block::Header],
		base: Block::Hash,
		targets: impl IntoIterator<Item = Block::Hash>,
	) -> Option<AncestryChain<Block>> {
		let ancestry: HashMap<_, _> =
			ancestry.iter().cloned().map(|h: Block::Header| (h.hash(), h)).collect();

		let mut descendants = HashSet::new();
		for mut current_hash in targets {
			while current_hash != base && descendants.insert(current_hash) {
				current_hash = *ancestry.get(&current_hash)?.parent_hash();
			}
		}

		Some(AncestryChain { ancestry, base, descendants })
	}
}

impl<Block: BlockT> finality_grandpa::Chain<Block::Hash, NumberFor<Block>> for AncestryChain<Block>
where
	NumberFor<Block>: finality_grandpa::BlockNumberOps,
{
	fn is_equal_or_descendent_of(&self, base: Block::Hash, block: Block::Hash) -> bool {
		base == block ||
			(base == self.base && self.descendants.contains(&block)) ||
			self.ancestry(base, block).is_ok()
	}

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

#[cfg(test)]
mod tests {
	use super::*;
	use assert_matches::assert_matches;
	use sp_consensus_grandpa::AuthoritySignature;
	use sp_core::{ed25519, H256};
	use sp_keyring::Ed25519Keyring;
	use std::time::{Duration, Instant};
	use substrate_test_runtime_client::runtime::{Block, Header};

	type SignedPrecommit =
		finality_grandpa::SignedPrecommit<H256, u64, AuthoritySignature, AuthorityId>;

	const ROUND: u64 = 1;
	const SET_ID: u64 = 0;

	/// Headers `0..=len`, each the parent of the next.
	fn chain(len: u64) -> Vec<Header> {
		let mut headers = vec![Header::new(
			0,
			Default::default(),
			Default::default(),
			Default::default(),
			Default::default(),
		)];
		for number in 1..=len {
			let parent_hash = headers.last().unwrap().hash();
			headers.push(Header::new(
				number,
				Default::default(),
				Default::default(),
				parent_hash,
				Default::default(),
			));
		}
		headers
	}

	fn precommit(target: &Header) -> finality_grandpa::Precommit<H256, u64> {
		finality_grandpa::Precommit { target_hash: target.hash(), target_number: *target.number() }
	}

	fn signed(voter: Ed25519Keyring, target: &Header) -> SignedPrecommit {
		signed_in(SET_ID, voter, target)
	}

	fn signed_in(set_id: u64, voter: Ed25519Keyring, target: &Header) -> SignedPrecommit {
		let precommit = precommit(target);
		let message = finality_grandpa::Message::Precommit(precommit.clone());
		let payload = sp_consensus_grandpa::localized_payload(ROUND, set_id, &message);
		SignedPrecommit {
			precommit,
			signature: voter.sign(&payload).into(),
			id: voter.public().into(),
		}
	}

	fn justification(
		target: &Header,
		precommits: Vec<SignedPrecommit>,
		votes_ancestries: Vec<Header>,
	) -> GrandpaJustification<Block> {
		sp_consensus_grandpa::GrandpaJustification {
			round: ROUND,
			commit: finality_grandpa::Commit {
				target_hash: target.hash(),
				target_number: *target.number(),
				precommits,
			},
			votes_ancestries,
		}
		.into()
	}

	fn authorities(voters: &[Ed25519Keyring]) -> AuthorityList {
		voters.iter().map(|voter| (voter.public().into(), 1)).collect()
	}

	#[test]
	fn precommit_weight_is_bounded_at_twice_the_set() {
		use Ed25519Keyring::{Alice, Bob, Charlie};

		// What a round of three voters (`f == 0`) with one equivocator commits to:
		// `finalizing_precommits` keeps both of Alice's votes, weight 4 > total + f.
		let headers = chain(2);
		let voters = authorities(&[Alice, Bob, Charlie]);
		let precommits = vec![
			signed(Alice, &headers[1]),
			signed(Alice, &headers[2]),
			signed(Bob, &headers[1]),
			signed(Charlie, &headers[1]),
		];
		let mut just = justification(&headers[1], precommits, vec![headers[2].clone()]);
		just.verify(SET_ID, &voters).unwrap();

		// Padding up to twice the set weight is accepted, one more precommit is not.
		let duplicate = just.justification.commit.precommits[3].clone();
		just.justification.commit.precommits.resize(6, duplicate.clone());
		just.verify(SET_ID, &voters).unwrap();

		just.justification.commit.precommits.push(duplicate);
		just.verify(SET_ID, &voters).unwrap_err();
	}

	#[test]
	fn duplicate_ancestry_headers_are_rejected() {
		use Ed25519Keyring::{Alice, Bob, Charlie, Dave};

		let headers = chain(2);
		let voters = authorities(&[Alice, Bob, Charlie, Dave]);
		let precommits = vec![
			signed(Alice, &headers[1]),
			signed(Bob, &headers[2]),
			signed(Charlie, &headers[2]),
			signed(Dave, &headers[2]),
		];
		let mut just = justification(&headers[2], precommits, vec![headers[2].clone()]);
		just.verify(SET_ID, &voters).unwrap();

		just.justification.votes_ancestries.push(headers[2].clone());
		just.verify(SET_ID, &voters).unwrap_err();
	}

	#[test]
	fn precommit_from_unknown_voter_is_rejected() {
		let headers = chain(1);
		let precommits = vec![
			signed(Ed25519Keyring::Alice, &headers[1]),
			signed(Ed25519Keyring::Bob, &headers[1]),
		];
		justification(&headers[1], precommits, vec![])
			.verify(SET_ID, &authorities(&[Ed25519Keyring::Alice]))
			.unwrap_err();
	}

	#[test]
	fn ancestry_must_be_exactly_the_routes_to_the_base() {
		use Ed25519Keyring::{Alice, Bob, Charlie, Dave};

		let headers = chain(2);
		let voters = authorities(&[Alice, Bob, Charlie, Dave]);
		let precommits = |bob: &Header| {
			vec![
				signed(Alice, &headers[1]),
				signed(Bob, bob),
				signed(Charlie, &headers[2]),
				signed(Dave, &headers[2]),
			]
		};
		let mut just =
			justification(&headers[2], precommits(&headers[2]), vec![headers[2].clone()]);
		just.verify(SET_ID, &voters).unwrap();

		// `from_commit` never includes the base or anything below it.
		for extra in [&headers[1], &headers[0]] {
			let mut padded = just.clone();
			padded.justification.votes_ancestries.push(extra.clone());
			padded.verify(SET_ID, &voters).unwrap_err();
		}

		// A target at the base's height on another fork does not reach the base.
		let sibling = Header::new(
			1,
			H256::repeat_byte(1),
			Default::default(),
			headers[0].hash(),
			Default::default(),
		);
		let forked = justification(
			&headers[2],
			precommits(&sibling),
			vec![headers[2].clone(), sibling.clone()],
		);
		assert!(matches!(
			forked.verify(SET_ID, &voters),
			Err(ClientError::BadJustification(msg)) if msg.contains("ancestry proof")
		));

		// Nor does a target whose route is missing a header.
		just.justification.votes_ancestries.clear();
		just.verify(SET_ID, &voters).unwrap_err();
	}

	#[test]
	fn previous_set_justification_is_outdated_only_with_a_quorum() {
		use Ed25519Keyring::{Alice, Bob, Charlie, Dave};

		let headers = chain(1);
		let voters = authorities(&[Alice, Bob, Charlie, Dave]);
		let previous = [Alice, Bob, Charlie, Dave].map(|voter| signed(voter, &headers[1]));
		assert_matches!(
			justification(&headers[1], previous.to_vec(), vec![]).verify(SET_ID + 1, &voters),
			Err(ClientError::OutdatedJustification)
		);

		let precommits = vec![signed(Alice, &headers[1]), signed_in(SET_ID + 1, Bob, &headers[1])];
		assert_matches!(
			justification(&headers[1], precommits, vec![]).verify(SET_ID + 1, &voters),
			Err(ClientError::BadJustification(_))
		);
	}

	#[test]
	fn previous_set_justification_counts_only_current_voters() {
		use Ed25519Keyring::{Alice, Bob, Charlie, Dave, Eve, Ferdie};

		let headers = chain(1);
		let previous = [Alice, Bob, Charlie, Dave].map(|voter| signed(voter, &headers[1]));
		let just = justification(&headers[1], previous.to_vec(), vec![]);
		assert_matches!(
			just.verify(SET_ID + 1, &authorities(&[Alice, Bob, Charlie, Eve])),
			Err(ClientError::OutdatedJustification)
		);
		assert_matches!(
			just.verify(SET_ID + 1, &authorities(&[Alice, Bob, Eve, Ferdie])),
			Err(ClientError::BadJustification(_))
		);
	}

	#[test]
	fn invalid_signatures_are_rejected_before_the_ancestry_is_checked() {
		let headers = chain(100_000);
		let (base, target) = (&headers[0], headers.last().unwrap());

		let voters: AuthorityList = (0..600u16)
			.map(|i| {
				let mut raw = [0; 32];
				raw[..2].copy_from_slice(&i.to_le_bytes());
				(ed25519::Public::from_raw(raw).into(), 1)
			})
			.collect();
		let unsigned = |(id, _): &(AuthorityId, u64), target| SignedPrecommit {
			precommit: precommit(target),
			signature: AuthoritySignature::from(ed25519::Signature::from_raw([0; 64])),
			id: id.clone(),
		};
		let mut precommits = vec![unsigned(&voters[0], base)];
		precommits.extend(voters[1..].iter().map(|voter| unsigned(voter, target)));
		let just = justification(target, precommits, headers[1..].to_vec());

		let start = Instant::now();
		just.verify(SET_ID, &voters).unwrap_err();
		assert!(start.elapsed() < Duration::from_secs(1), "took {:?}", start.elapsed());
	}

	#[test]
	fn ancestry_check_does_not_grow_with_the_number_of_precommits() {
		use sp_core::Pair;

		let headers = chain(20_000);
		let (base, target) = (&headers[0], headers.last().unwrap());

		let pairs: Vec<_> = (0..600u16)
			.map(|i| {
				let mut seed = [0; 32];
				seed[..2].copy_from_slice(&i.to_le_bytes());
				ed25519::Pair::from_seed(&seed)
			})
			.collect();
		let voters: AuthorityList = pairs.iter().map(|pair| (pair.public().into(), 1)).collect();
		let sign = |pair: &ed25519::Pair, target| {
			let precommit = precommit(target);
			let message = finality_grandpa::Message::Precommit(precommit.clone());
			let payload = sp_consensus_grandpa::localized_payload(ROUND, SET_ID, &message);
			SignedPrecommit {
				precommit,
				signature: pair.sign(&payload).into(),
				id: pair.public().into(),
			}
		};

		// A supermajority for the target plus one vote for the base, padded with duplicates.
		let mut precommits = vec![sign(&pairs[0], base)];
		precommits.extend(pairs[1..=401].iter().map(|pair| sign(pair, target)));
		precommits.resize(799, precommits[1].clone());
		let distant_base = justification(target, precommits.clone(), headers[1..].to_vec());

		// The same signatures and headers without the vote for the base, so nothing is walked.
		precommits[0] = precommits[1].clone();
		let no_walk = justification(target, precommits, headers[1..].to_vec());

		// Best of three, so that one descheduling on a loaded machine does not fail the test.
		let timed = |just: &GrandpaJustification<Block>| {
			(0..3)
				.map(|_| {
					let start = Instant::now();
					let result = just.verify(SET_ID, &voters);
					(start.elapsed(), result)
				})
				.min_by_key(|(elapsed, _)| *elapsed)
				.expect("three runs; qed")
		};
		let (no_walk_time, result) = timed(&no_walk);
		result.unwrap_err();
		let (distant_base_time, result) = timed(&distant_base);
		result.unwrap();
		assert!(distant_base_time < no_walk_time * 5, "{distant_base_time:?} vs {no_walk_time:?}");
	}
}
