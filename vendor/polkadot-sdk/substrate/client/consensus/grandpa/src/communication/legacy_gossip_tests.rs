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
	raw.extend(
		LegacyCommit {
			target_hash: H256::from([1; 32]),
			target_number: 12,
			precommits: vec![crate::Precommit::<Header>::new(H256::from([1; 32]), 12)],
			auth_data: vec![
				(signature(3), [0x42; 32]),
				(signature(4), [0x81; 32]),
				(signature(5), [0x84; 32]),
				(signature(6), [0x43; 32]),
			],
		}
		.encode(),
	);
	raw
}

fn legacy_catch_up() -> Vec<u8> {
	let mut raw = vec![4];
	raw.extend(0u64.encode());
	raw.extend(
		LegacyCatchUp {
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
		}
		.encode(),
	);
	raw
}

// PROTECTED_REGRESSION: pre-PQ Commit/CatchUp IDs remain raw 32-byte values; changes require
// explicit human approval.
#[test]
fn legacy_commit_and_catch_up_decode_colliding_nonfinal_ids() {
	let activation = PqGrandpaActivation::Legacy(Some(1));
	assert!(GossipMessage::<Block>::decode_all(&mut &legacy_commit()[..]).is_err());
	assert!(GossipMessage::<Block>::decode_all(&mut &legacy_catch_up()[..]).is_err());
	let decoded = GossipMessage::<Block>::decode_with_legacy(&legacy_commit(), activation).unwrap();
	let GossipMessage::Commit(commit) = decoded else { panic!("expected commit") };
	assert_eq!(commit.round, Round(7));
	assert_eq!(
		commit.message.auth_data.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>(),
		vec![
			AuthorityId::Legacy([0x42; 32]),
			AuthorityId::Legacy([0x81; 32]),
			AuthorityId::Legacy([0x84; 32]),
			AuthorityId::Legacy([0x43; 32]),
		]
	);

	let decoded =
		GossipMessage::<Block>::decode_with_legacy(&legacy_catch_up(), activation).unwrap();
	let GossipMessage::CatchUp(ref catch_up) = decoded else { panic!("expected catch up") };
	assert_eq!(catch_up.message.prevotes[0].id, AuthorityId::Legacy([0x82; 32]));
	assert_eq!(catch_up.message.precommits[1].id, AuthorityId::Legacy([0x83; 32]));
	assert_eq!(
		catch_up.message.precommits[0].signature,
		sp_core::ed25519::Signature::from_raw(signature(4)).into()
	);
	assert_eq!(decoded.encode_with_legacy(activation).unwrap(), legacy_catch_up());
}

#[test]
fn legacy_gossip_rejects_trailing_bytes_and_pq_set_fallback() {
	let mut raw = legacy_commit();
	raw.push(0);
	assert!(
		GossipMessage::<Block>::decode_with_legacy(&raw, PqGrandpaActivation::Legacy(Some(1)),)
			.is_err()
	);
	assert!(GossipMessage::<Block>::decode_with_legacy(
		&legacy_commit(),
		PqGrandpaActivation::Legacy(Some(0)),
	)
	.is_err());
	assert!(GossipMessage::<Block>::decode_with_legacy(
		&legacy_commit(),
		PqGrandpaActivation::Unavailable,
	)
	.is_err());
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
fn mixed_network_accepts_only_forwardable_commit_bytes() {
	let activation = PqGrandpaActivation::Legacy(Some(1));
	let raw = legacy_commit();
	let message = GossipMessage::<Block>::decode_wire(&raw, activation).unwrap();
	assert!(GossipMessage::<Block>::decode_wire(&message.encode(), activation).is_err());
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
				(
					sp_core::ed25519::Signature::from_raw(signature(3)).into(),
					AuthorityId::Legacy([0x42; 32]),
				),
				(
					sp_core::ed25519::Signature::from_raw(signature(4)).into(),
					AuthorityId::Legacy([0x81; 32]),
				),
			],
		},
	});
	let encoded = message.encode();
	let decoded =
		GossipMessage::<Block>::decode_with_legacy(&encoded, PqGrandpaActivation::Legacy(Some(1)))
			.unwrap();
	assert_eq!(decoded.encode(), encoded);
}

// PROTECTED_REGRESSION: colliding IDs in pre-PQ outgoing global gossip must remain raw for v498
// peers; changes require explicit human approval.
#[test]
fn legacy_outgoing_global_gossip_matches_v498_exactly() {
	let activation = PqGrandpaActivation::Legacy(Some(1));
	let commit = GossipMessage::<Block>::decode_with_legacy(&legacy_commit(), activation).unwrap();
	assert_ne!(commit.encode(), legacy_commit());
	assert_eq!(commit.encode_with_legacy(activation).unwrap(), legacy_commit());
	let catch_up =
		GossipMessage::<Block>::decode_with_legacy(&legacy_catch_up(), activation).unwrap();
	assert_eq!(catch_up.encode_with_legacy(activation).unwrap(), legacy_catch_up());

	let pq_set = GossipMessage::<Block>::Commit(FullCommitMessage {
		round: Round(1),
		set_id: SetId(1),
		message: CompactCommit::<Header> {
			target_hash: H256::from([1; 32]),
			target_number: 1,
			precommits: Vec::new(),
			auth_data: vec![(
				sp_core::ed25519::Signature::from_raw(signature(3)).into(),
				AuthorityId::Legacy([0x81; 32]),
			)],
		},
	});
	assert_eq!(pq_set.encode_with_legacy(activation).unwrap(), pq_set.encode());
	assert_eq!(
		pq_set.encode_with_legacy(PqGrandpaActivation::Unavailable).unwrap(),
		pq_set.encode(),
	);
	assert_ne!(pq_set.encode(), legacy_commit());
}

#[test]
fn legacy_live_vote_roundtrips_with_colliding_id_and_reserved_sig_prefix() {
	let mut sig = [0x33u8; 64];
	sig[0] = 0xff;
	sig[1] = 0xff;
	sig[2] = 0x01;
	let id = [0x82u8; 32];
	let msg = crate::Message::<Header>::Precommit(crate::Precommit::<Header>::new(
		H256::from([9; 32]),
		44,
	));
	let mut raw = Vec::new();
	0u8.encode_to(&mut raw);
	Round(3).encode_to(&mut raw);
	SetId(0).encode_to(&mut raw);
	msg.encode_to(&mut raw);
	sig.encode_to(&mut raw);
	id.encode_to(&mut raw);

	let activation = PqGrandpaActivation::Legacy(Some(1));
	let decoded = GossipMessage::<Block>::decode_with_legacy(&raw, activation).unwrap();
	let GossipMessage::Vote(ref vote) = decoded else {
		panic!("expected Vote");
	};
	assert_eq!(vote.round, Round(3));
	assert_eq!(vote.set_id, SetId(0));
	assert_eq!(vote.message.id, AuthorityId::Legacy(id));
	assert_eq!(vote.message.signature, sp_core::ed25519::Signature::from_raw(sig).into());
	// Outgoing pre-PQ Vote matches v498 wire bytes exactly (#64).
	assert_eq!(decoded.encode_with_legacy(activation).unwrap(), raw);
	// Canonical encoding also roundtrips cleanly with escaped [0xff, 0xff] sig (#12).
	let canonical = decoded.encode();
	assert_ne!(canonical, raw);
	assert_eq!(
		GossipMessage::<Block>::decode_with_legacy(&canonical, activation)
			.unwrap()
			.encode(),
		canonical
	);
	// PQ set rejects legacy raw Vote decoding.
	assert!(GossipMessage::<Block>::decode_with_legacy(&raw, PqGrandpaActivation::Legacy(Some(0)))
		.is_err());
}

#[test]
fn pq_to_pq_rotation_preserves_activation_boundary_for_in_flight_messages() {
	use crate::{
		authorities::{AuthoritySet, SharedAuthoritySet},
		communication::gossip::GossipValidator,
		environment::VoterSetState,
		Config,
	};
	use sp_consensus_grandpa::AuthoritySignature;
	use subtensor_pq_consensus::{ConsensusSchemeId, PqAuthoritySignature};

	let pq_seed5 = [0x51u8; 32];
	let pq_id5 = AuthorityId::new(
		ConsensusSchemeId::MlDsa44,
		ConsensusSchemeId::MlDsa44.public_from_seed(&pq_seed5).unwrap(),
	)
	.unwrap();
	let pq_seed6 = [0x52u8; 32];
	let pq_id6 = AuthorityId::new(
		ConsensusSchemeId::MlDsa65,
		ConsensusSchemeId::MlDsa65.public_from_seed(&pq_seed6).unwrap(),
	)
	.unwrap();

	// 1. SharedAuthoritySet keeps the earliest PQ activation set ID (5) across a 5 -> 6 rotation.
	let set5 = AuthoritySet::<H256, u64>::new(
		vec![(pq_id5.clone(), 1)],
		5,
		fork_tree::ForkTree::new(),
		Vec::new(),
		crate::AuthoritySetChanges::empty(),
	)
	.unwrap();
	let shared: SharedAuthoritySet<H256, u64> = set5.into();
	assert_eq!(shared.pq_grandpa_from_set_id(), PqGrandpaActivation::Legacy(Some(5)));
	shared.set_pq_grandpa_from_set_id(PqGrandpaActivation::Legacy(Some(6)));
	assert_eq!(shared.pq_grandpa_from_set_id(), PqGrandpaActivation::Legacy(Some(5)));

	// 2. Build a tagged PQ Vote from the preceding PQ set 5.
	let msg = crate::Message::<Header>::Precommit(crate::Precommit::<Header>::new(
		H256::from([5; 32]),
		55,
	));
	let sig_bytes = ConsensusSchemeId::MlDsa44
		.sign(&pq_seed5, b"vote", subtensor_pq_consensus::GRANDPA_CONTEXT, None)
		.unwrap();
	let vote5 = GossipMessage::<Block>::Vote(crate::communication::gossip::VoteMessage {
		message: finality_grandpa::SignedMessage {
			message: msg,
			signature: AuthoritySignature::Ml(
				PqAuthoritySignature::new(ConsensusSchemeId::MlDsa44, sig_bytes).unwrap(),
			),
			id: pq_id5,
		},
		round: Round(1),
		set_id: SetId(5),
	});
	let wire5 = vote5.encode();

	let config = Config {
		gossip_duration: std::time::Duration::from_millis(333),
		justification_generation_period: 1,
		keystore: None,
		name: None,
		local_role: sc_network::config::Role::Authority,
		observer_enabled: false,
		telemetry: None,
		protocol_name: "/grandpa/test".into(),
	};
	let set_state = crate::environment::SharedVoterSetState::from(VoterSetState::<Block>::live(
		6,
		&AuthoritySet::genesis(vec![(pq_id6.clone(), 1)]).unwrap(),
		(H256::zero(), 0),
	));
	let (validator, _reports) = GossipValidator::<Block>::new(config, set_state, None, None);
	validator.note_set(SetId(5), vec![pq_id6.clone()], |_, _| {});
	validator.set_pq_grandpa_from_set_id(PqGrandpaActivation::Legacy(Some(5)));
	// Rotate to set 6 (also PQ): validator must preserve boundary 5 and not penalize set 5 wire bytes.
	validator.note_set(SetId(6), vec![pq_id6.clone()], |_, _| {});
	validator.set_pq_grandpa_from_set_id(PqGrandpaActivation::Legacy(Some(6)));

	let peer = sc_network_types::PeerId::random();
	let (action, _, _) = validator.do_validate(&peer, &wire5);
	match action {
		crate::communication::gossip::Action::Discard(cost) => {
			assert_eq!(cost, crate::communication::cost::PAST_REJECTION);
		},
		other => panic!("expected clean PAST_REJECTION Discard, got {other:?}"),
	}

	// 3. Even a freshly warp-synced node initialized directly at PQ set 6 (activation = Some(6))
	//    must not penalize an in-flight tagged packet from preceding PQ set 5 as malformed.
	let config2 = Config {
		gossip_duration: std::time::Duration::from_millis(333),
		justification_generation_period: 1,
		keystore: None,
		name: None,
		local_role: sc_network::config::Role::Authority,
		observer_enabled: false,
		telemetry: None,
		protocol_name: "/grandpa/test".into(),
	};
	let set_state2 = crate::environment::SharedVoterSetState::from(VoterSetState::<Block>::live(
		6,
		&AuthoritySet::genesis(vec![(pq_id6.clone(), 1)]).unwrap(),
		(H256::zero(), 0),
	));
	let (fresh_validator, _reports) =
		GossipValidator::<Block>::new(config2, set_state2, None, None);
	fresh_validator.note_set(SetId(6), vec![pq_id6], |_, _| {});
	fresh_validator.set_pq_grandpa_from_set_id(PqGrandpaActivation::Legacy(Some(6)));
	let (action2, _, _) = fresh_validator.do_validate(&peer, &wire5);
	match action2 {
		crate::communication::gossip::Action::Discard(cost) => {
			assert_eq!(cost, crate::communication::cost::PAST_REJECTION);
		},
		other => {
			panic!("expected clean PAST_REJECTION Discard for warp-synced node, got {other:?}")
		},
	}
}
