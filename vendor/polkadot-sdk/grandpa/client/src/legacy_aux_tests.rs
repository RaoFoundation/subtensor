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
        HasVoted::Yes(
            dummy_id(),
            Vote::Propose(PrimaryPropose::new(H256::random(), 2)),
        ),
    );
    current_rounds.insert(5, HasVoted::No);
    current_rounds.insert(6, HasVoted::No);
    VoterSetState::Live {
        completed_rounds,
        current_rounds,
    }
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
                            }
                            _ => panic!("legacy fixture must contain a legacy signature"),
                        },
                        id: *vote.id.legacy_bytes().unwrap(),
                    })
                    .collect(),
            })
            .collect(),
        set_id: rounds.set_info().0,
        voters: rounds
            .set_info()
            .1
            .iter()
            .map(|id| *id.legacy_bytes().unwrap())
            .collect(),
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
        vec![
            (AuthorityId::Legacy([0x82; 32]), 1),
            (AuthorityId::Legacy([0x42; 32]), 1),
        ],
        0,
        ForkTree::new(),
        Vec::new(),
        AuthoritySetChanges::empty(),
    )
    .unwrap();
    let set_state = voter_set_state_with_stale_rounds(&authority_set);
    let mut raw = Vec::new();
    match &set_state {
        VoterSetState::Live {
            completed_rounds, ..
        } => {
            raw.push(0);
            raw.extend(encode_legacy_completed_rounds(completed_rounds));
        }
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
            }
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
            }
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
    assert_eq!(
        loaded.authority_set.inner().current_authorities,
        authority_set.current_authorities
    );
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
        let VoterSetState::Live {
            completed_rounds, ..
        } = &mut set_state
        else {
            unreachable!()
        };
        let mut completed = completed_rounds.last().clone();
        let signature = sp_consensus_grandpa::AuthoritySignature::from(
            sp_core::ed25519::Signature::from_raw([9; 64]),
        );
        completed
            .votes
            .push(SignedMessage::<<TestBlock as BlockT>::Header> {
                message: crate::Message::<<TestBlock as BlockT>::Header>::Prevote(Prevote::<
                    <TestBlock as BlockT>::Header,
                >::new(
                    H256::random(),
                    5,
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
        VoterSetState::Live {
            completed_rounds, ..
        } => {
            raw.push(0);
            raw.extend(encode_legacy_completed_rounds(completed_rounds));
        }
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
    assert_eq!(
        loaded.set_state.has_voted(6),
        HasVoted::LegacyYes(AuthorityId::Legacy([0x82; 32]))
    );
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
    assert!(
        !vote.can_propose(),
        "legacy restart must not propose again in the same round"
    );
    assert!(
        !vote.can_prevote(),
        "legacy restart must not prevote again in the same round"
    );
    assert!(
        !vote.can_precommit(),
        "legacy restart must not precommit again in the same round"
    );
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
        vec![
            (AuthorityId::Legacy([0x82; 32]), 3),
            (AuthorityId::Legacy([0x42; 32]), 7),
        ],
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
                delay_kind: DelayKind::Best {
                    median_last_finalized: 19,
                },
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
    assert_eq!(
        client.get_aux(AUTHORITY_SET_KEY).unwrap().unwrap(),
        authority_set.encode()
    );
    let restored =
        load_persistent::<TestBlock, _, _>(&client, H256::random(), 0, || unreachable!()).unwrap();
    assert_eq!(*restored.authority_set.inner(), authority_set);
}

#[test]
fn legacy_current_rounds_reject_truncated_input() {
    let client = MemoryAux::default();
    client
        .insert_aux(&[(SET_STATE_KEY, &[0, 4][..])], &[])
        .unwrap();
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
    let restored = load_voter_set_state::<TestBlock, _>(&client)
        .unwrap()
        .unwrap();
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
        VoterSetState::Live {
            completed_rounds, ..
        } => {
            raw.push(0);
            raw.extend(encode_legacy_completed_rounds(completed_rounds));
        }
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
    assert_eq!(
        loaded.set_state.read().completed_rounds(),
        set_state.completed_rounds()
    );
    let vote = loaded.set_state.has_voted(6);
    assert_eq!(vote, HasVoted::LegacyYes(AuthorityId::Legacy([0x82; 32])));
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
        VoterSetState::Live {
            completed_rounds, ..
        } => {
            raw.push(0);
            raw.extend(encode_legacy_completed_rounds(completed_rounds));
        }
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
    let replay = loaded
        .set_state
        .vote_for_replay(6, Some(&AuthorityId::Legacy([0x82; 32])));
    assert_eq!(
        replay,
        HasVoted::Yes(
            AuthorityId::Legacy([0x82; 32]),
            Vote::Precommit(None, prevote, precommit),
        )
    );
    assert!(!replay.can_propose());
    assert!(!replay.can_prevote());
    assert!(!replay.can_precommit());
    assert_eq!(
        loaded.set_state.has_voted(6),
        HasVoted::LegacyYes(AuthorityId::Legacy([0x82; 32])),
        "replay must not weaken the persistent legacy vote barrier"
    );
}
