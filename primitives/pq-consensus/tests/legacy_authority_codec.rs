#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use codec::{DecodeAll, Encode};
use subtensor_pq_consensus::{ConsensusSchemeId, PqAuthorityId};

fn key(tag: u8) -> PqAuthorityId {
    PqAuthorityId::Legacy([tag; 32])
}

#[test]
fn legacy_tags_in_every_position_and_weighted_lists() {
    for tag in 0x80..=0x84 {
        for count in [4, 20] {
            for position in 0..count {
                let keys = (0..count)
                    .map(|index| key(if index == position { tag } else { 0x42 }))
                    .collect::<Vec<_>>();
                let decoded = Vec::<PqAuthorityId>::decode_all(&mut &keys.encode()[..]).unwrap();
                assert_eq!(decoded, keys);
                let weighted = keys.iter().cloned().map(|key| (key, 7)).collect::<Vec<_>>();
                assert_eq!(
                    Vec::<(PqAuthorityId, u64)>::decode_all(&mut &weighted.encode()[..]).unwrap(),
                    weighted
                );
            }
        }
    }
}

#[test]
fn mixed_legacy_and_pq_roundtrip() {
    let keys = vec![
        key(0x82),
        PqAuthorityId::new(ConsensusSchemeId::MlDsa44, vec![4; 1312]).unwrap(),
        key(0x01),
        PqAuthorityId::new(ConsensusSchemeId::SlhDsaShake128s, vec![5; 32]).unwrap(),
    ];
    assert_eq!(
        Vec::<PqAuthorityId>::decode_all(&mut &keys.encode()[..]).unwrap(),
        keys
    );
}

#[test]
fn noncolliding_encoding_is_unchanged() {
    let keys = vec![key(0x00), key(0x85), key(0xff)];
    let raw = [0x00; 32]
        .into_iter()
        .chain([0x85; 32])
        .chain([0xff; 32])
        .collect::<Vec<_>>();
    assert_eq!(keys.encode(), [vec![12], raw].concat());
}

#[test]
fn finney_genesis_key_roundtrips_in_list() {
    let raw =
        hex::decode("57f8dc2f5ab09467896f47300f0424385e0621c4869aa60c02be9adcc98a0d1d").unwrap();
    let key = PqAuthorityId::from_raw_vec(&raw).unwrap();
    assert_eq!(key.encode(), raw);
    let keys = vec![key.clone(), self::key(1)];
    assert_eq!(
        Vec::<PqAuthorityId>::decode_all(&mut &keys.encode()[..]).unwrap(),
        keys
    );
}

#[test]
fn ten_thousand_random_sets_of_each_size() {
    let mut state = 0x9e3779b97f4a7c15u64;
    for count in [4, 20] {
        for _ in 0..10_000 {
            let keys = (0..count)
                .map(|_| {
                    let mut bytes = [0; 32];
                    for chunk in bytes.chunks_exact_mut(8) {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        chunk.copy_from_slice(&state.to_le_bytes());
                    }
                    PqAuthorityId::Legacy(bytes)
                })
                .collect::<Vec<_>>();
            assert_eq!(
                Vec::<PqAuthorityId>::decode_all(&mut &keys.encode()[..]).unwrap(),
                keys
            );
            let weighted = keys.into_iter().map(|key| (key, 1)).collect::<Vec<_>>();
            assert_eq!(
                Vec::<(PqAuthorityId, u64)>::decode_all(&mut &weighted.encode()[..]).unwrap(),
                weighted
            );
        }
    }
}

#[test]
fn raw_legacy_runtime_responses_decode_by_length() {
    let mut raw = vec![16];
    let mut weighted = vec![16];
    for tag in [0x81, 0x80, 0x83, 0x84] {
        raw.extend([tag; 32]);
        weighted.extend([tag; 32]);
        weighted.extend(9u64.encode());
    }
    let keys = PqAuthorityId::decode_legacy_authorities(&raw).unwrap();
    assert_eq!(keys, [0x81, 0x80, 0x83, 0x84].map(key));
    let keys = PqAuthorityId::decode_legacy_weighted_authorities(&weighted).unwrap();
    assert_eq!(keys.len(), 4);
    assert!(
        keys.iter()
            .all(|(key, weight)| *weight == 9 && key.legacy_bytes().is_some())
    );
    let mut nested = weighted;
    nested.extend(3u64.encode());
    let mut input = &nested[..];
    let keys = PqAuthorityId::decode_legacy_weighted_authorities_from(&mut input).unwrap();
    assert_eq!(keys.len(), 4);
    assert_eq!(u64::decode_all(&mut input).unwrap(), 3);
}
