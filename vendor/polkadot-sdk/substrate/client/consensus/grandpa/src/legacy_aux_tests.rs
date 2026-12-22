#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use super::*;
use crate::{
	environment::{CompletedRound, CompletedRounds, CurrentRounds, Vote},
	Precommit, Prevote, SignedMessage,
};
use finality_grandpa::PrimaryPropose;
use sc_client_api::backend::AuxStore;
use sp_consensus_grandpa::AuthorityId;
use sp_core::H256;
use sp_runtime::{
	generic::{Block, Header},
	traits::{BlakeTwo256, Header as HeaderT},
	OpaqueExtrinsic,
};
use std::{cell::RefCell, collections::BTreeMap};

type TestBlock = Block<Header<u64, BlakeTwo256>, OpaqueExtrinsic>;

#[derive(Default)]
struct MemoryAux(RefCell<BTreeMap<Vec<u8>, Vec<u8>>>);

impl AuxStore for MemoryAux {
	fn insert_aux<'a, 'b: 'a, 'c: 'a, I, D>(&self, insert: I, delete: D) -> ClientResult<()>
	where
		I: IntoIterator<Item = &'a (&'c [u8], &'c [u8])>,
		D: IntoIterator<Item = &'a &'b [u8]>,
	{
		let mut values = self.0.borrow_mut();
		for (key, value) in insert {
			values.insert(key.to_vec(), value.to_vec());
		}
		for key in delete {
			values.remove(*key);
		}
		Ok(())
	}

	fn get_aux(&self, key: &[u8]) -> ClientResult<Option<Vec<u8>>> {
		Ok(self.0.borrow().get(key).cloned())
	}
}

fn dummy_id() -> AuthorityId {
	AuthorityId::Legacy([1; 32])
}

fn voter_set_state_with_stale_rounds(
	authority_set: &AuthoritySet<H256, u64>,
) -> VoterSetState<TestBlock> {
	let round_state = RoundState::genesis((H256::random(), 0));
	let completed_rounds = CompletedRounds::new(
		CompletedRound::<TestBlock> {
			number: 5,
			state: round_state.clone(),
			base: round_state.prevote_ghost.unwrap(),
			votes: vec![],
		},
		authority_set.set_id,
		authority_set,
	);
	let mut current_rounds = CurrentRounds::<TestBlock>::new();
	current_rounds.insert(1, HasVoted::No);
	current_rounds.insert(
		2,
		HasVoted::Yes(dummy_id(), Vote::Propose(PrimaryPropose::new(H256::random(), 2))),
	);
	current_rounds.insert(5, HasVoted::No);
	current_rounds.insert(6, HasVoted::No);
	VoterSetState::Live { completed_rounds, current_rounds }
}

fn encode_legacy_completed_rounds<Block: BlockT>(rounds: &CompletedRounds<Block>) -> Vec<u8> {
	#[derive(Encode)]
	struct LegacySignedMessage<'a, Header: HeaderT> {
		message: &'a crate::Message<Header>,
		signature: sp_core::ed25519::Signature,
		id: [u8; 32],
	}
	#[derive(Encode)]
	struct LegacyCompletedRound<'a, Block: BlockT> {
		number: RoundNumber,
		state: &'a RoundState<Block::Hash, NumberFor<Block>>,
		base: &'a (Block::Hash, NumberFor<Block>),
		votes: Vec<LegacySignedMessage<'a, Block::Header>>,
	}
	#[derive(Encode)]
	struct LegacyCompletedRounds<'a, Block: BlockT> {
		rounds: Vec<LegacyCompletedRound<'a, Block>>,
		set_id: SetId,
		voters: Vec<[u8; 32]>,
	}
	LegacyCompletedRounds {
		rounds: rounds
			.iter()
			.map(|round| LegacyCompletedRound::<Block> {
				number: round.number,
				state: &round.state,
				base: &round.base,
				votes: round
					.votes
					.iter()
					.map(|vote| LegacySignedMessage {
						message: &vote.message,
						signature: match &vote.signature {
							sp_consensus_grandpa::AuthoritySignature::Legacy(signature) => {
								sp_core::ed25519::Signature::from_raw(
									AsRef::<[u8]>::as_ref(&signature).try_into().unwrap(),
								)
							},
							_ => panic!("legacy fixture must contain a legacy signature"),
						},
						id: *vote.id.legacy_bytes().unwrap(),
					})
					.collect(),
			})
			.collect(),
		set_id: rounds.set_info().0,
		voters: rounds.set_info().1.iter().map(|id| *id.legacy_bytes().unwrap()).collect(),
	}
	.encode()
}

// A legacy colliding signed vote must survive the in-place aux upgrade without
// permitting a second vote in that same round.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn legacy_current_rounds_survive_codec_change() {
	let client = MemoryAux::default();
	let authority_set = AuthoritySet::<H256, u64>::new(
		vec![(AuthorityId::Legacy([0x82; 32]), 1), (AuthorityId::Legacy([0x42; 32]), 1)],
		0,
		ForkTree::new(),
		Vec::new(),
		AuthoritySetChanges::empty(),
	)
	.unwrap();
	let set_state = voter_set_state_with_stale_rounds(&authority_set);
	let mut raw = Vec::new();
	match &set_state {
		VoterSetState::Live { completed_rounds, .. } => {
			raw.push(0);
			raw.extend(encode_legacy_completed_rounds(completed_rounds));
		},
		_ => unreachable!(),
	}
	raw.extend(codec::Compact(4u32).encode());
	for round in [1u64, 2, 5, 6] {
		raw.extend(round.encode());
		match round {
			1 => raw.push(0),
			2 => {
				raw.extend([1]);
				raw.extend([0x82; 32]);
				raw.extend([0]);
				raw.extend(H256::random().encode());
				raw.extend(2u64.encode());
			},
			5 => {
				raw.extend([1]);
				raw.extend([0x42; 32]);
				raw.extend([2, 0]);
				raw.extend(H256::random().encode());
				raw.extend(5u64.encode());
				raw.extend([7; 64]);
				raw.extend(H256::random().encode());
				raw.extend(5u64.encode());
				raw.extend([8; 64]);
			},
			6 => raw.push(0),
			_ => unreachable!(),
		}
	}
	client
		.insert_aux(
			&[
				(VERSION_KEY, &3u32.encode()[..]),
				(AUTHORITY_SET_KEY, authority_set.encode().as_slice()),
				(SET_STATE_KEY, &raw[..]),
			],
			&[],
		)
		.unwrap();
	let loaded =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	assert_eq!(loaded.authority_set.inner().current_authorities, authority_set.current_authorities);
	assert_eq!(
		&*loaded.set_state.read(),
		&VoterSetState::Live {
			completed_rounds: set_state.completed_rounds(),
			current_rounds: [(6, HasVoted::No)].into(),
		}
	);

	let restored =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	let vote = restored.set_state.has_voted(6);
	assert!(vote.can_propose());
	assert!(vote.can_prevote());
	assert!(vote.can_precommit());
}

// A live pre-501 signed vote must remain a persistent full-round vote barrier
// after decoding, saving, and reloading the aux database.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn legacy_signed_vote_prevents_second_vote_after_restart() {
	let client = MemoryAux::default();
	let authority_set = AuthoritySet::<H256, u64>::new(
		vec![(AuthorityId::Legacy([0x82; 32]), 1)],
		0,
		ForkTree::new(),
		Vec::new(),
		AuthoritySetChanges::empty(),
	)
	.unwrap();
	let set_state = {
		let mut set_state = voter_set_state_with_stale_rounds(&authority_set);
		let VoterSetState::Live { completed_rounds, .. } = &mut set_state else { unreachable!() };
		let mut completed = completed_rounds.last().clone();
		let signature = sp_consensus_grandpa::AuthoritySignature::from(
			sp_core::ed25519::Signature::from_raw([9; 64]),
		);
		completed.votes.push(SignedMessage::<<TestBlock as BlockT>::Header> {
			message: crate::Message::<<TestBlock as BlockT>::Header>::Prevote(Prevote::<
				<TestBlock as BlockT>::Header,
			>::new(
				H256::random(), 5
			)),
			signature,
			id: AuthorityId::Legacy([0x82; 32]),
		});
		completed_rounds.push(completed);
		set_state
	};
	let expected_history = set_state.completed_rounds();
	let mut raw = Vec::new();
	match &set_state {
		VoterSetState::Live { completed_rounds, .. } => {
			raw.push(0);
			raw.extend(encode_legacy_completed_rounds(completed_rounds));
		},
		_ => unreachable!(),
	}
	raw.extend(codec::Compact(1u32).encode());
	raw.extend(6u64.encode());
	raw.extend([1]);
	raw.extend([0x82; 32]);
	raw.extend([2, 0]);
	raw.extend(H256::random().encode());
	raw.extend(6u64.encode());
	raw.extend([7; 64]);
	raw.extend(H256::random().encode());
	raw.extend(6u64.encode());
	raw.extend([8; 64]);
	client
		.insert_aux(
			&[
				(VERSION_KEY, &3u32.encode()[..]),
				(AUTHORITY_SET_KEY, authority_set.encode().as_slice()),
				(SET_STATE_KEY, &raw[..]),
			],
			&[],
		)
		.unwrap();

	let loaded =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	assert_eq!(loaded.set_state.read().completed_rounds(), expected_history);
	assert_eq!(loaded.set_state.has_voted(6), HasVoted::LegacyYes(AuthorityId::Legacy([0x82; 32])));
	let mut expected_current = CurrentRounds::<TestBlock>::new();
	expected_current.insert(6, loaded.set_state.has_voted(6));
	let expected = VoterSetState::Live {
		completed_rounds: loaded.set_state.read().completed_rounds(),
		current_rounds: expected_current,
	};
	write_voter_set_state(&client, &expected).unwrap();

	let restored =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	let vote = restored.set_state.has_voted(6);
	assert_eq!(vote, HasVoted::LegacyYes(AuthorityId::Legacy([0x82; 32])));
	assert!(!vote.can_propose(), "legacy restart must not propose again in the same round");
	assert!(!vote.can_prevote(), "legacy restart must not prevote again in the same round");
	assert!(!vote.can_precommit(), "legacy restart must not precommit again in the same round");
	assert_eq!(restored.set_state.has_voted(6), vote);
	let mismatched_id =
		HasVoted::<<TestBlock as BlockT>::Header>::LegacyYes(AuthorityId::Legacy([0x42; 32]));
	assert!(!mismatched_id.can_propose());
	assert!(!mismatched_id.can_prevote());
	assert!(!mismatched_id.can_precommit());
}

// Pre-501 persisted authority sets with colliding raw IDs must remain intact
// across the in-place restart, with identical IDs, weights, and set history.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn legacy_authority_set_survives_codec_change() {
	let client = MemoryAux::default();
	let mut authority_set = AuthoritySet::<H256, u64>::new(
		vec![(AuthorityId::Legacy([0x82; 32]), 3), (AuthorityId::Legacy([0x42; 32]), 7)],
		11,
		ForkTree::new(),
		Vec::new(),
		AuthoritySetChanges::empty(),
	)
	.unwrap();
	authority_set
		.add_pending_change(
			PendingChange {
				next_authorities: vec![(AuthorityId::Legacy([0x81; 32]), 9)],
				delay: 5,
				canon_height: 20,
				canon_hash: H256::random(),
				delay_kind: DelayKind::Best { median_last_finalized: 19 },
			},
			&|_, _| -> Result<bool, std::convert::Infallible> { Ok(true) },
		)
		.unwrap();
	let mut raw = Vec::new();
	for (id, weight) in &authority_set.current_authorities {
		raw.extend(id.legacy_bytes().unwrap());
		raw.extend(weight.encode());
	}
	let mut current = codec::Compact(authority_set.current_authorities.len() as u32).encode();
	current.extend(raw);
	raw = current;
	raw.extend(authority_set.set_id.encode());
	raw.extend(ForkTree::<H256, u64, PendingChange<H256, u64>>::new().encode());
	let changes: Vec<_> = authority_set.pending_changes().collect();
	raw.extend(codec::Compact(changes.len() as u32).encode());
	for change in changes {
		let mut pending = codec::Compact(change.next_authorities.len() as u32).encode();
		for (id, weight) in &change.next_authorities {
			pending.extend(id.legacy_bytes().unwrap());
			pending.extend(weight.encode());
		}
		pending.extend(change.delay.encode());
		pending.extend(change.canon_height.encode());
		pending.extend(change.canon_hash.encode());
		pending.extend(change.delay_kind.encode());
		raw.extend(pending);
	}
	raw.extend(authority_set.authority_set_changes.encode());
	let set_state = VoterSetState::<TestBlock>::Paused {
		completed_rounds: voter_set_state_with_stale_rounds(&authority_set).completed_rounds(),
	};
	client
		.insert_aux(
			&[
				(VERSION_KEY, &3u32.encode()[..]),
				(AUTHORITY_SET_KEY, &raw[..]),
				(SET_STATE_KEY, set_state.encode().as_slice()),
			],
			&[],
		)
		.unwrap();
	let loaded =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	assert_eq!(*loaded.authority_set.inner(), authority_set);
	// Pre-PQ authority set remains in rollback-compatible legacy encoding on load (#63).
	assert_eq!(client.get_aux(AUTHORITY_SET_KEY).unwrap().unwrap(), raw);
	assert_eq!(authority_set.encode_for_aux(), raw);
	let restored =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	assert_eq!(*restored.authority_set.inner(), authority_set);
}

#[test]
fn legacy_current_rounds_reject_truncated_input() {
	let client = MemoryAux::default();
	client.insert_aux(&[(SET_STATE_KEY, &[0, 4][..])], &[]).unwrap();
	assert!(load_voter_set_state::<TestBlock, _>(&client).is_err());
}

#[test]
fn later_rounds_remain_votable_after_legacy_vote() {
	let client = MemoryAux::default();
	let authority_set = AuthoritySet::<H256, u64>::new(
		vec![(AuthorityId::Legacy([0x82; 32]), 1)],
		0,
		ForkTree::new(),
		Vec::new(),
		AuthoritySetChanges::empty(),
	)
	.unwrap();
	let mut current_rounds = CurrentRounds::<TestBlock>::new();
	current_rounds.insert(6, HasVoted::LegacyYes(AuthorityId::Legacy([0x82; 32])));
	let state = VoterSetState::Live {
		completed_rounds: voter_set_state_with_stale_rounds(&authority_set).completed_rounds(),
		current_rounds,
	};
	write_voter_set_state(&client, &state).unwrap();
	let restored = load_voter_set_state::<TestBlock, _>(&client).unwrap().unwrap();
	let shared = SharedVoterSetState::new(restored);
	let previous = shared.has_voted(6);
	assert!(!previous.can_propose());
	assert!(!previous.can_prevote());
	assert!(!previous.can_precommit());
	let next = shared.has_voted(7);
	assert!(next.can_propose());
	assert!(next.can_prevote());
	assert!(next.can_precommit());
}

#[test]
fn classical_legacy_yes_remains_legacy_encoded_for_downgrade() {
	let client = MemoryAux::default();
	let authority_set = AuthoritySet::<H256, u64>::new(
		vec![(AuthorityId::Legacy([0x82; 32]), 1)],
		0,
		ForkTree::new(),
		Vec::new(),
		AuthoritySetChanges::empty(),
	)
	.unwrap();
	let completed_rounds = voter_set_state_with_stale_rounds(&authority_set).completed_rounds();
	let prevote_hash = H256::repeat_byte(0xaa);
	let precommit_hash = H256::repeat_byte(0xbb);
	let mut raw_signed = Vec::new();
	raw_signed.push(0u8);
	raw_signed.extend(encode_legacy_completed_rounds(&completed_rounds));
	raw_signed.extend(codec::Compact(2u32).encode());
	// Round 6: historical signed Precommit with real hashes and non-zero signatures.
	raw_signed.extend(6u64.encode());
	raw_signed.push(1u8);
	raw_signed.extend([0x82; 32]);
	raw_signed.extend([2u8, 0u8]);
	raw_signed.extend(prevote_hash.encode());
	raw_signed.extend(60u64.encode());
	raw_signed.extend([0x77u8; 64]);
	raw_signed.extend(precommit_hash.encode());
	raw_signed.extend(61u64.encode());
	raw_signed.extend([0x88u8; 64]);
	// Round 7: unvoted.
	raw_signed.extend(7u64.encode());
	raw_signed.push(0u8);

	client
		.insert_aux(
			&[
				(VERSION_KEY, &3u32.encode()[..]),
				(AUTHORITY_SET_KEY, authority_set.encode_for_aux().as_slice()),
				(SET_STATE_KEY, &raw_signed[..]),
			],
			&[],
		)
		.unwrap();

	// 1. Historical-signed-only rewrite preserves exact original targets and signatures verbatim
	//    (never substituting zero hashes/numbers/signatures or switching to PQ format, #63).
	let loaded =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	let state_only_historical = VoterSetState::Live {
		completed_rounds: loaded.set_state.read().completed_rounds(),
		current_rounds: BTreeMap::from([
			(6, HasVoted::LegacyYes(AuthorityId::Legacy([0x82; 32]))),
			(7, HasVoted::No),
		]),
	};
	write_voter_set_state(&client, &state_only_historical).unwrap();
	let persisted_only_historical = client.get_aux(SET_STATE_KEY).unwrap().unwrap();
	assert_eq!(persisted_only_historical, raw_signed);
	assert!(client.get_aux(LEGACY_SIGNED_ROUNDS_KEY).unwrap().is_none());

	// 2. Mixed state (historical signed round 6 + newly cast classical vote in round 7) writes
	//    SET_STATE_KEY in v498's unsigned legacy format with real targets for BOTH rounds, so
	//    rollback to v498 recovers the original vote targets instead of failing on PQ format.
	let vote7 = Vote::<<TestBlock as BlockT>::Header>::Prevote(
		None,
		Prevote::<<TestBlock as BlockT>::Header>::new(H256::repeat_byte(0xcc), 70),
	);
	let state_mixed = VoterSetState::Live {
		completed_rounds: completed_rounds.clone(),
		current_rounds: BTreeMap::from([
			(6, HasVoted::LegacyYes(AuthorityId::Legacy([0x82; 32]))),
			(7, HasVoted::Yes(AuthorityId::Legacy([0x82; 32]), vote7.clone())),
		]),
	};
	write_voter_set_state(&client, &state_mixed).unwrap();
	let persisted_mixed = client.get_aux(SET_STATE_KEY).unwrap().unwrap();
	assert_ne!(persisted_mixed, state_mixed.encode());
	assert!(VoterSetState::<TestBlock>::decode_all(&mut &persisted_mixed[..]).is_err());
	// A v498 node decodes SET_STATE_KEY directly as unsigned legacy VoterSetState with real targets.
	let v498_view = VoterSetState::<TestBlock>::decode_with_legacy(&persisted_mixed).unwrap();
	let VoterSetState::Live { current_rounds: v498_rounds, .. } = v498_view else {
		panic!("expected live voter state");
	};
	assert_eq!(
		v498_rounds.get(&6),
		Some(&HasVoted::Yes(
			AuthorityId::Legacy([0x82; 32]),
			Vote::Precommit(
				None,
				Prevote::<<TestBlock as BlockT>::Header>::new(prevote_hash, 60),
				Precommit::<<TestBlock as BlockT>::Header>::new(precommit_hash, 61),
			),
		))
	);
	assert_eq!(
		v498_rounds.get(&7),
		Some(&HasVoted::Yes(AuthorityId::Legacy([0x82; 32]), vote7.clone()))
	);
	// Meanwhile, reloading on the upgraded 501 node keeps round 6 as LegacyYes barrier + round 7 live.
	let reloaded_mixed =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	assert_eq!(
		reloaded_mixed.set_state.has_voted(6),
		HasVoted::LegacyYes(AuthorityId::Legacy([0x82; 32]))
	);
	assert_eq!(
		reloaded_mixed.set_state.has_voted(7),
		HasVoted::Yes(AuthorityId::Legacy([0x82; 32]), vote7.clone())
	);

	// 3. Once round 6 retires and only round 7 remains, the sidecar key is cleaned up automatically.
	let state_only_current = VoterSetState::Live {
		completed_rounds,
		current_rounds: BTreeMap::from([(
			7,
			HasVoted::Yes(AuthorityId::Legacy([0x82; 32]), vote7),
		)]),
	};
	write_voter_set_state(&client, &state_only_current).unwrap();
	assert!(client.get_aux(LEGACY_SIGNED_ROUNDS_KEY).unwrap().is_none());
}

// A live pre-501 HasVoted::Precommit stores no signatures: failing to decode it
// would prevent a voting validator from restarting without equivocating.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn live_legacy_precommit_without_signatures_survives_restart() {
	let client = MemoryAux::default();
	let authority_set = AuthoritySet::<H256, u64>::new(
		vec![(AuthorityId::Legacy([0x82; 32]), 1)],
		0,
		ForkTree::new(),
		Vec::new(),
		AuthoritySetChanges::empty(),
	)
	.unwrap();
	let set_state = voter_set_state_with_stale_rounds(&authority_set);
	let mut raw = Vec::new();
	match &set_state {
		VoterSetState::Live { completed_rounds, .. } => {
			raw.push(0);
			raw.extend(encode_legacy_completed_rounds(completed_rounds));
		},
		_ => unreachable!(),
	}
	raw.extend(codec::Compact(1u32).encode());
	raw.extend(6u64.encode());
	raw.extend([1]);
	raw.extend([0x82; 32]);
	raw.extend([2, 0]);
	raw.extend(H256::random().encode());
	raw.extend(6u64.encode());
	raw.extend(H256::random().encode());
	raw.extend(6u64.encode());
	client
		.insert_aux(
			&[
				(VERSION_KEY, &3u32.encode()[..]),
				(AUTHORITY_SET_KEY, authority_set.encode().as_slice()),
				(SET_STATE_KEY, &raw[..]),
			],
			&[],
		)
		.unwrap();

	let loaded =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	assert_eq!(loaded.set_state.read().completed_rounds(), set_state.completed_rounds());
	let vote = loaded.set_state.has_voted(6);
	assert!(matches!(
		vote,
		HasVoted::Yes(ref id, Vote::Precommit(..)) if *id == AuthorityId::Legacy([0x82; 32])
	));
	assert!(!vote.can_propose());
	assert!(!vote.can_prevote());
	assert!(!vote.can_precommit());
}

// Dropping an exact unsigned live legacy precommit leaves a simultaneous restart
// with no votes to rebroadcast and can halt finality indefinitely.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn live_legacy_precommit_is_replayed_without_weakening_vote_barrier() {
	let client = MemoryAux::default();
	let authority_set = AuthoritySet::<H256, u64>::new(
		vec![(AuthorityId::Legacy([0x82; 32]), 1)],
		0,
		ForkTree::new(),
		Vec::new(),
		AuthoritySetChanges::empty(),
	)
	.unwrap();
	let set_state = voter_set_state_with_stale_rounds(&authority_set);
	let mut raw = Vec::new();
	match &set_state {
		VoterSetState::Live { completed_rounds, .. } => {
			raw.push(0);
			raw.extend(encode_legacy_completed_rounds(completed_rounds));
		},
		_ => unreachable!(),
	}
	raw.extend(codec::Compact(1u32).encode());
	raw.extend(6u64.encode());
	raw.extend([1]);
	raw.extend([0x82; 32]);
	raw.extend([2, 0]);
	let prevote = Prevote::<<TestBlock as BlockT>::Header>::new(H256::from([11; 32]), 6);
	let precommit = Precommit::<<TestBlock as BlockT>::Header>::new(H256::from([12; 32]), 6);
	raw.extend(prevote.encode());
	raw.extend(precommit.encode());
	client
		.insert_aux(
			&[
				(VERSION_KEY, &3u32.encode()[..]),
				(AUTHORITY_SET_KEY, authority_set.encode().as_slice()),
				(SET_STATE_KEY, &raw[..]),
			],
			&[],
		)
		.unwrap();

	let loaded =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	let expected_vote = HasVoted::Yes(
		AuthorityId::Legacy([0x82; 32]),
		Vote::Precommit(None, prevote.clone(), precommit.clone()),
	);
	let replay = loaded.set_state.vote_for_replay(6, Some(&AuthorityId::Legacy([0x82; 32])));
	assert_eq!(replay, expected_vote);
	assert!(!replay.can_propose());
	assert!(!replay.can_prevote());
	assert!(!replay.can_precommit());
	assert_eq!(loaded.set_state.has_voted(6), expected_vote);
	// Persisting and reloading preserves the exact replay vote across double restarts (#62).
	write_voter_set_state(&client, &loaded.set_state.read()).unwrap();
	let reloaded =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	assert_eq!(
		reloaded.set_state.vote_for_replay(6, Some(&AuthorityId::Legacy([0x82; 32]))),
		expected_vote
	);
	assert_eq!(
		reloaded.set_state.vote_for_replay(6, Some(&AuthorityId::Legacy([0x42; 32]))),
		HasVoted::No
	);
}

#[test]
fn unsigned_legacy_prevote_can_advance_to_precommit_and_survives_stale_pruning() {
	let client = MemoryAux::default();
	let authority_set = AuthoritySet::<H256, u64>::new(
		vec![(AuthorityId::Legacy([0x82; 32]), 1)],
		0,
		ForkTree::new(),
		Vec::new(),
		AuthoritySetChanges::empty(),
	)
	.unwrap();
	let set_state = voter_set_state_with_stale_rounds(&authority_set);
	let mut raw = Vec::new();
	match &set_state {
		VoterSetState::Live { completed_rounds, .. } => {
			raw.push(0);
			raw.extend(encode_legacy_completed_rounds(completed_rounds));
		},
		_ => unreachable!(),
	}
	// Include stale round 4 plus live round 6 with an unsigned Prevote so startup prunes & writes.
	let prevote = Prevote::<<TestBlock as BlockT>::Header>::new(H256::from([21; 32]), 6);
	raw.extend(codec::Compact(2u32).encode());
	raw.extend(4u64.encode());
	raw.push(0);
	raw.extend(6u64.encode());
	raw.push(1);
	raw.extend([0x82; 32]);
	raw.extend([1, 0]);
	raw.extend(prevote.encode());
	client
		.insert_aux(
			&[
				(VERSION_KEY, &3u32.encode()[..]),
				(AUTHORITY_SET_KEY, authority_set.encode_for_aux().as_slice()),
				(SET_STATE_KEY, &raw[..]),
			],
			&[],
		)
		.unwrap();

	let loaded =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	let vote = loaded.set_state.has_voted(6);
	assert_eq!(
		vote,
		HasVoted::Yes(AuthorityId::Legacy([0x82; 32]), Vote::Prevote(None, prevote.clone()))
	);
	// Resumed round can still advance to Precommit cleanly (#40) and persists across restart (#62).
	assert!(!vote.can_propose());
	assert!(!vote.can_prevote());
	assert!(vote.can_precommit());

	let restarted =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	assert_eq!(
		restarted.set_state.vote_for_replay(6, Some(&AuthorityId::Legacy([0x82; 32]))),
		vote
	);
}

#[test]
fn v0_v1_v2_migrations_handle_colliding_keys_and_do_not_bump_version_on_error() {
	// Corrupted v2 AUTHORITY_SET_KEY must fail WITHOUT bumping VERSION_KEY to 3 (#66).
	let client = MemoryAux::default();
	client
		.insert_aux(
			&[(VERSION_KEY, &2u32.encode()[..]), (AUTHORITY_SET_KEY, &[0xff, 0x01][..])],
			&[],
		)
		.unwrap();
	assert!(
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).is_err()
	);
	assert_eq!(load_decode::<_, u32>(&client, VERSION_KEY).unwrap(), Some(2));

	// Legacy v0 DB with raw [0x82; 32] key migrates cleanly and sets VERSION_KEY = 3.
	let client = MemoryAux::default();
	let mut v0_raw = codec::Compact(1u32).encode();
	v0_raw.extend([0x82; 32]);
	v0_raw.extend(5u64.encode());
	v0_raw.extend(2u64.encode()); // set_id
	v0_raw.extend(codec::Compact(0u32).encode()); // pending_changes
	client.insert_aux(&[(AUTHORITY_SET_KEY, v0_raw.as_slice())], &[]).unwrap();
	let loaded =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	assert_eq!(load_decode::<_, u32>(&client, VERSION_KEY).unwrap(), Some(3));
	assert_eq!(
		loaded.authority_set.inner().current_authorities,
		vec![(AuthorityId::Legacy([0x82; 32]), 5)]
	);

	// Legacy v2 DB with raw [0x82; 32] key and legacy SET_STATE_KEY migrates atomically.
	let client = MemoryAux::default();
	let mut v2_raw = codec::Compact(1u32).encode();
	v2_raw.extend([0x82; 32]);
	v2_raw.extend(7u64.encode());
	v2_raw.extend(4u64.encode()); // set_id
	v2_raw.extend(ForkTree::<H256, u64, PendingChange<H256, u64>>::new().encode());
	v2_raw.extend(codec::Compact(0u32).encode()); // pending_forced_changes
	client
		.insert_aux(
			&[(VERSION_KEY, &2u32.encode()[..]), (AUTHORITY_SET_KEY, v2_raw.as_slice())],
			&[],
		)
		.unwrap();
	let loaded =
		load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
	assert_eq!(load_decode::<_, u32>(&client, VERSION_KEY).unwrap(), Some(3));
	assert_eq!(
		loaded.authority_set.inner().current_authorities,
		vec![(AuthorityId::Legacy([0x82; 32]), 7)]
	);
}
