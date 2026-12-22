// This file is part of Subtensor.
// SPDX-License-Identifier: GPL-3.0-or-later WITH Classpath-exception-2.0

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use super::*;
use sp_core::{ed25519::Signature, H256};
use substrate_test_runtime_client::runtime::Block;

fn legacy_justification_bytes(hash: H256) -> Vec<u8> {
	let mut bytes = 7u64.encode();
	bytes.extend(hash.encode());
	bytes.extend(42u64.encode());
	bytes.extend(codec::Compact(1u32).encode());
	bytes.extend(hash.encode());
	bytes.extend(42u64.encode());
	bytes.extend(AsRef::<[u8]>::as_ref(&Signature::from_raw([9; 64])));
	bytes.extend([0x82; 32]);
	bytes.extend(codec::Compact(0u32).encode());
	bytes
}

#[test]
fn outer_legacy_warp_proof_decodes_colliding_signed_precommits() {
	let hash = H256::random();
	let mut bytes = codec::Compact(1u32).encode();
	let header = substrate_test_runtime_client::runtime::Header::new(
		42,
		H256::random(),
		H256::random(),
		hash,
		Default::default(),
	);
	bytes.extend(header.encode());
	bytes.extend(legacy_justification_bytes(hash));
	bytes.push(1);
	let proof = WarpSyncProof::<Block>::decode_with_legacy(&bytes).unwrap();
	assert_eq!(proof.proofs.len(), 1);
	assert!(proof.is_finished);
	let fragment = &proof.proofs[0];
	assert_eq!(fragment.header, header);
	assert_eq!(fragment.justification.justification.round, 7);
	let signed = &fragment.justification.justification.commit.precommits[0];
	assert_eq!(signed.id, crate::AuthorityId::Legacy([0x82; 32]));
	let canonical = proof.encode();
	assert_eq!(
		WarpSyncProof::<Block>::decode_all(&mut &canonical[..]).unwrap().encode(),
		canonical
	);
}

#[test]
fn ordinary_outer_warp_proof_retains_canonical_decode() {
	let hash = H256::random();
	let justification = sp_consensus_grandpa::GrandpaJustification {
		round: 7,
		commit: finality_grandpa::Commit {
			target_hash: hash,
			target_number: 42,
			precommits: vec![finality_grandpa::SignedPrecommit {
				precommit: finality_grandpa::Precommit::new(hash, 42),
				signature: Signature::from_raw([9; 64]).into(),
				id: crate::AuthorityId::Legacy([0x42; 32]),
			}],
		},
		votes_ancestries: Vec::new(),
	};
	let proof = WarpSyncProof::<Block> {
		proofs: vec![WarpSyncFragment {
			header: substrate_test_runtime_client::runtime::Header::new(
				42,
				H256::random(),
				H256::random(),
				hash,
				Default::default(),
			),
			justification: justification.into(),
		}],
		is_finished: true,
	};
	let encoded = proof.encode();
	assert_eq!(WarpSyncProof::<Block>::decode_with_legacy(&encoded).unwrap().encode(), encoded,);
}

#[test]
fn legacy_outer_warp_proof_rejects_trailing_bytes() {
	let mut bytes = codec::Compact(0u32).encode();
	bytes.push(1);
	bytes.push(0);
	assert!(WarpSyncProof::<Block>::decode_with_legacy(&bytes).is_err());
}

// All-legacy warp sync proofs must encode with raw 32-byte voter IDs so v498 peers
// syncing from upgraded nodes can verify pre-PQ handoffs, while PQ proofs stay canonical.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn warp_proof_encode_with_legacy_matches_v498_wire_format_for_classical_sets() {
	let hash = H256::random();
	let header = substrate_test_runtime_client::runtime::Header::new(
		42,
		H256::random(),
		H256::random(),
		hash,
		Default::default(),
	);
	let legacy_justification = sp_consensus_grandpa::GrandpaJustification {
		round: 7,
		commit: finality_grandpa::Commit {
			target_hash: hash,
			target_number: 42,
			precommits: vec![finality_grandpa::SignedPrecommit {
				precommit: finality_grandpa::Precommit::new(hash, 42),
				signature: Signature::from_raw([9; 64]).into(),
				id: crate::AuthorityId::Legacy([0x82; 32]),
			}],
		},
		votes_ancestries: Vec::new(),
	};
	let proof = WarpSyncProof::<Block> {
		proofs: vec![WarpSyncFragment {
			header: header.clone(),
			justification: legacy_justification.into(),
		}],
		is_finished: true,
	};
	let wire = proof.encode_with_legacy();
	// Exact v498 wire layout: Compact(1) || header || raw 32-byte-ID justification || true.
	let mut expected_v498 = codec::Compact(1u32).encode();
	expected_v498.extend(header.encode());
	expected_v498.extend(legacy_justification_bytes(hash));
	expected_v498.push(1);
	assert_eq!(wire, expected_v498);
	// Upgraded nodes must decode the v498-encoded proof cleanly too.
	let decoded = WarpSyncProof::<Block>::decode_with_legacy(&wire).unwrap();
	assert_eq!(decoded.proofs.len(), 1);
	assert_eq!(
		decoded.proofs[0].justification.justification.commit.precommits[0].id,
		crate::AuthorityId::Legacy([0x82; 32]),
	);

	// Any PQ fragment switches the warp proof to canonical tagged encoding.
	let ml_pk = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44
		.public_from_seed(&[7u8; 32])
		.unwrap();
	let ml_id = crate::AuthorityId::new(subtensor_pq_consensus::ConsensusSchemeId::MlDsa44, ml_pk)
		.unwrap();
	let pq_proof = WarpSyncProof::<Block> {
		proofs: vec![WarpSyncFragment {
			header,
			justification: sp_consensus_grandpa::GrandpaJustification {
				round: 8,
				commit: finality_grandpa::Commit {
					target_hash: hash,
					target_number: 42,
					precommits: vec![finality_grandpa::SignedPrecommit {
						precommit: finality_grandpa::Precommit::new(hash, 42),
						signature: sp_consensus_grandpa::AuthoritySignature::Ml(
							subtensor_pq_consensus::PqAuthoritySignature {
								scheme: subtensor_pq_consensus::ConsensusSchemeId::MlDsa44,
								signature: vec![0x11; 2420],
							},
						),
						id: ml_id,
					}],
				},
				votes_ancestries: Vec::new(),
			}
			.into(),
		}],
		is_finished: true,
	};
	assert_eq!(pq_proof.encode_with_legacy(), pq_proof.encode());
}
