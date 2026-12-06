#![allow(clippy::unwrap_used)]

use super::*;
use sp_core::H256;
use substrate_test_runtime_client::runtime::{Block, Header};

type LegacyId = [u8; 32];
type LegacySignature = [u8; 64];
type LegacySignedPrevote = finality_grandpa::SignedPrevote<
	<Header as sp_runtime::traits::Header>::Hash,
	<Header as sp_runtime::traits::Header>::Number,
	LegacySignature,
	LegacyId,
>;
type LegacySignedPrecommit = finality_grandpa::SignedPrecommit<
	<Header as sp_runtime::traits::Header>::Hash,
	<Header as sp_runtime::traits::Header>::Number,
	LegacySignature,
	LegacyId,
>;

#[derive(Encode)]
struct LegacyCommit {
	target_hash: H256,
	target_number: u64,
	precommits: Vec<crate::Precommit<Header>>,
	auth_data: Vec<(LegacySignature, LegacyId)>,
}

#[derive(Encode)]
struct LegacyCatchUp {
	round_number: u64,
	prevotes: Vec<LegacySignedPrevote>,
	precommits: Vec<LegacySignedPrecommit>,
	base_hash: H256,
	base_number: u64,
}

fn signature(byte: u8) -> LegacySignature {
	[byte; 64]
}

fn legacy_commit() -> Vec<u8> {
	let mut raw = vec![1];
	raw.extend(7u64.encode());
	raw.extend(0u64.encode());
	raw.extend(LegacyCommit {
		target_hash: H256::from([1; 32]),
		target_number: 12,
		precommits: vec![crate::Precommit::<Header>::new(H256::from([1; 32]), 12)],
		auth_data: vec![
			(signature(3), [0x42; 32]),
			(signature(4), [0x81; 32]),
			(signature(5), [0x84; 32]),
			(signature(6), [0x43; 32]),
		],
	}.encode());
	raw
}

fn legacy_catch_up() -> Vec<u8> {
	let mut raw = vec![4];
	raw.extend(0u64.encode());
	raw.extend(LegacyCatchUp {
		round_number: 7,
		prevotes: vec![LegacySignedPrevote {
			prevote: crate::Prevote::<Header>::new(H256::from([1; 32]), 12),
			signature: signature(3),
			id: [0x82; 32],
		}],
		precommits: vec![
			LegacySignedPrecommit {
				precommit: crate::Precommit::<Header>::new(H256::from([1; 32]), 12),
				signature: signature(4),
				id: [0x43; 32],
			},
			LegacySignedPrecommit {
				precommit: crate::Precommit::<Header>::new(H256::from([1; 32]), 12),
				signature: signature(5),
				id: [0x83; 32],
			},
		],
		base_hash: H256::from([1; 32]),
		base_number: 12,
	}.encode());
	raw
}

// PROTECTED_REGRESSION: pre-PQ Commit/CatchUp IDs remain raw 32-byte values; changes require explicit human approval.
#[test]
fn legacy_commit_and_catch_up_decode_colliding_nonfinal_ids() {
	let activation = PqGrandpaActivation::Legacy(Some(1));
	assert!(GossipMessage::<Block>::decode_all(&mut &legacy_commit()[..]).is_err());
	assert!(GossipMessage::<Block>::decode_all(&mut &legacy_catch_up()[..]).is_err());
	let decoded = GossipMessage::<Block>::decode_with_legacy(&legacy_commit(), activation).unwrap();
	let GossipMessage::Commit(commit) = decoded else { panic!("expected commit") };
	assert_eq!(commit.round, Round(7));
	assert_eq!(commit.message.auth_data.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>(), vec![
		AuthorityId::Legacy([0x42; 32]),
		AuthorityId::Legacy([0x81; 32]),
		AuthorityId::Legacy([0x84; 32]),
		AuthorityId::Legacy([0x43; 32]),
	]);

	let decoded = GossipMessage::<Block>::decode_with_legacy(&legacy_catch_up(), activation).unwrap();
	let GossipMessage::CatchUp(ref catch_up) = decoded else { panic!("expected catch up") };
	assert_eq!(catch_up.message.prevotes[0].id, AuthorityId::Legacy([0x82; 32]));
	assert_eq!(catch_up.message.precommits[1].id, AuthorityId::Legacy([0x83; 32]));
	assert_eq!(catch_up.message.precommits[0].signature, sp_core::ed25519::Signature::from_raw(signature(4)).into());
	assert_eq!(decoded.encode_with_legacy(activation).unwrap(), legacy_catch_up());
}

#[test]
fn legacy_gossip_rejects_trailing_bytes_and_pq_set_fallback() {
	let mut raw = legacy_commit();
	raw.push(0);
	assert!(GossipMessage::<Block>::decode_with_legacy(
		&raw,
		PqGrandpaActivation::Legacy(Some(1)),
	).is_err());
	assert!(GossipMessage::<Block>::decode_with_legacy(
		&legacy_commit(),
		PqGrandpaActivation::Legacy(Some(0)),
	).is_err());
	assert!(GossipMessage::<Block>::decode_with_legacy(
		&legacy_commit(),
		PqGrandpaActivation::Unavailable,
	).is_err());
	assert_eq!(
		GossipMessage::<Block>::decode_with_legacy(
			&legacy_commit(),
			PqGrandpaActivation::Legacy(Some(1)),
		)
		.unwrap()
		.encode_with_legacy(PqGrandpaActivation::Legacy(None))
		.unwrap(),
		legacy_commit(),
	);
}

#[test]
fn current_commit_retains_normal_decode() {
	let message = GossipMessage::<Block>::Commit(FullCommitMessage {
		round: Round(7),
		set_id: SetId(0),
		message: CompactCommit::<Header> {
			target_hash: H256::from([1; 32]),
			target_number: 12,
			precommits: vec![crate::Precommit::<Header>::new(H256::from([1; 32]), 12)],
			auth_data: vec![
				(sp_core::ed25519::Signature::from_raw(signature(3)).into(), AuthorityId::Legacy([0x42; 32])),
				(sp_core::ed25519::Signature::from_raw(signature(4)).into(), AuthorityId::Legacy([0x81; 32])),
			],
		},
	});
	let encoded = message.encode();
	let decoded = GossipMessage::<Block>::decode_with_legacy(
		&encoded,
		PqGrandpaActivation::Legacy(Some(1)),
	).unwrap();
	assert_eq!(decoded.encode(), encoded);
}

// PROTECTED_REGRESSION: colliding IDs in pre-PQ outgoing global gossip must remain raw for v498 peers; changes require explicit human approval.
#[test]
fn legacy_outgoing_global_gossip_matches_v498_exactly() {
	let activation = PqGrandpaActivation::Legacy(Some(1));
	let commit = GossipMessage::<Block>::decode_with_legacy(&legacy_commit(), activation).unwrap();
	assert_ne!(commit.encode(), legacy_commit());
	assert_eq!(commit.encode_with_legacy(activation).unwrap(), legacy_commit());
	let catch_up = GossipMessage::<Block>::decode_with_legacy(&legacy_catch_up(), activation).unwrap();
	assert_eq!(catch_up.encode_with_legacy(activation).unwrap(), legacy_catch_up());

	let pq_set = GossipMessage::<Block>::Commit(FullCommitMessage {
		round: Round(1),
		set_id: SetId(1),
		message: CompactCommit::<Header> {
			target_hash: H256::from([1; 32]),
			target_number: 1,
			precommits: Vec::new(),
			auth_data: vec![(sp_core::ed25519::Signature::from_raw(signature(3)).into(), AuthorityId::Legacy([0x81; 32]))],
		},
	});
	assert_eq!(pq_set.encode_with_legacy(activation).unwrap(), pq_set.encode());
	assert_eq!(
		pq_set.encode_with_legacy(PqGrandpaActivation::Unavailable).unwrap(),
		pq_set.encode(),
	);
	assert_ne!(pq_set.encode(), legacy_commit());
}
