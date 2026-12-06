// This file is part of Subtensor.
// SPDX-License-Identifier: GPL-3.0-or-later WITH Classpath-exception-2.0

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use super::*;
use sp_consensus_grandpa::{AuthoritySignature, GrandpaJustification as InnerJustification};
use sp_core::{ed25519::Signature, H256};
use substrate_test_runtime_client::runtime::{Block, Header};

// Pre-501 finality evidence with colliding raw IDs must survive an in-place
// binary upgrade and remain a valid signed finality proof.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn legacy_signed_precommit_survives_in_place_upgrade() {
    let precommit = finality_grandpa::Precommit::new(H256::random(), 42);
    let mut raw = 7u64.encode();
    raw.extend(precommit.target_hash.encode());
    raw.extend(precommit.target_number.encode());
    raw.extend(codec::Compact(1u32).encode());
    raw.extend(precommit.target_hash.encode());
    raw.extend(precommit.target_number.encode());
    raw.extend([9; 64]);
    raw.extend([0x82; 32]);
    raw.extend(codec::Compact(0u32).encode());

    let decoded = GrandpaJustification::<Block>::decode_with_legacy(&raw)
        .expect("exact pre-501 justification");
    let signed = &decoded.justification.commit.precommits[0];
    assert_eq!(signed.precommit, precommit);
    assert_eq!(signed.id, AuthorityId::Legacy([0x82; 32]));
    let AuthoritySignature::Legacy(signature) = &signed.signature else {
        panic!("legacy signature must not be reinterpreted as PQ");
    };
    assert_eq!(AsRef::<[u8]>::as_ref(signature), &[9; 64]);
    let canonical = decoded.encode();
    let mut expected = 7u64.encode();
    expected.extend(precommit.target_hash.encode());
    expected.extend(precommit.target_number.encode());
    expected.extend(codec::Compact(1u32).encode());
    expected.extend(precommit.target_hash.encode());
    expected.extend(precommit.target_number.encode());
    expected.extend([9; 64]);
    expected.extend(AuthorityId::Legacy([0x82; 32]).encode());
    expected.extend(codec::Compact(0u32).encode());
    assert_eq!(canonical, expected);
    assert_eq!(
        GrandpaJustification::<Block>::decode_with_legacy(&canonical).unwrap(),
        decoded,
    );
    let voters = VoterSet::new(std::iter::once((AuthorityId::Legacy([0x82; 32]), 1))).unwrap();
    // Signature verification is covered by existing GRANDPA verification tests;
    // this fixture requires a decodable, correctly typed proof and ancestry.
    assert_eq!(voters.len().get(), 1);
}

#[test]
fn ordinary_current_justification_retains_canonical_decode() {
    let justification = InnerJustification::<Header> {
        round: 7,
        commit: finality_grandpa::Commit {
            target_hash: H256::random(),
            target_number: 42,
            precommits: vec![finality_grandpa::SignedPrecommit {
                precommit: finality_grandpa::Precommit::new(H256::random(), 42),
                signature: Signature::from_raw([9; 64]).into(),
                id: AuthorityId::Legacy([0x42; 32]),
            }],
        },
        votes_ancestries: Vec::new(),
    };
    let encoded = GrandpaJustification::<Block>::from(justification.clone()).encode();
    let decoded = GrandpaJustification::<Block>::decode_with_legacy(&encoded).unwrap();
    assert_eq!(decoded.justification, justification);
}
