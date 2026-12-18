#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use codec::{Compact, Decode, Encode};
use subtensor_pq_consensus::PqAuthorityId;

#[test]
fn legacy_aura_runtime_response_converts_through_escaped_wire_keys() {
    let expected = [0x82, 0x3e, 0x4e, 0xf6].map(|tag| PqAuthorityId::Legacy([tag; 32]));
    let mut raw = Compact(4u32).encode();
    for key in &expected {
        raw.extend(key.legacy_bytes().unwrap());
    }
    let decoded = PqAuthorityId::decode_legacy_authorities(&raw).unwrap();
    let converted = decoded
        .into_iter()
        .map(|key| PqAuthorityId::decode(&mut key.encode().as_slice()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(converted, expected);
}
use sc_consensus_grandpa::find_legacy_change;
use sp_consensus_grandpa::GRANDPA_ENGINE_ID;
use sp_runtime::{
    Digest, DigestItem,
    generic::Header,
    traits::{BlakeTwo256, Header as _},
};

#[test]
fn scheduled_and_forced_legacy_digests_decode_by_exact_length() {
    for (kind, forced) in [(1, false), (2, true)] {
        let mut payload = vec![kind];
        if forced {
            payload.extend(11u64.encode());
        }
        payload.extend(Compact(4u32).encode());
        for tag in [0x82, 0x80, 0x83, 0x84] {
            payload.extend([tag; 32]);
            payload.extend(7u64.encode());
        }
        payload.extend(3u64.encode());
        let header = Header::<u64, BlakeTwo256>::new(
            1,
            Default::default(),
            Default::default(),
            Default::default(),
            Digest {
                logs: vec![DigestItem::Consensus(GRANDPA_ENGINE_ID, payload)],
            },
        );
        let (median, change) = find_legacy_change::<u64>(&header, forced).unwrap();
        assert_eq!(median, forced.then_some(11));
        assert_eq!(change.delay, 3);
        assert_eq!(change.next_authorities.len(), 4);
        assert!(
            change
                .next_authorities
                .iter()
                .enumerate()
                .all(|(index, (key, weight))| {
                    *weight == 7
                        && key.legacy_bytes() == Some(&[[0x82, 0x80, 0x83, 0x84][index]; 32])
                })
        );
    }
}
