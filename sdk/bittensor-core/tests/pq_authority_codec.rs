#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use bittensor_core::{
    codec::Value,
    runtime::{type_string::TypeSpec, Runtime},
};
use codec::{Compact, Encode};
use frame_metadata::{
    v14::{ExtrinsicMetadata, RuntimeMetadataV14},
    RuntimeMetadata, RuntimeMetadataPrefixed, META_RESERVED,
};
use scale_info::{meta_type, Path, Registry, TypeInfo};

#[derive(Clone, Copy, Encode, TypeInfo)]
#[allow(dead_code)]
#[repr(u8)]
enum ConsensusSchemeId {
    #[codec(index = 1)]
    SlhDsaShake128s = 1,
    #[codec(index = 2)]
    MlDsa44 = 2,
    #[codec(index = 3)]
    MlDsa65 = 3,
    #[codec(index = 4)]
    MlDsa87 = 4,
}

#[derive(Encode, TypeInfo)]
#[allow(dead_code)]
enum Authority {
    #[codec(index = 0)]
    Legacy([u8; 32]),
    #[codec(index = 1)]
    Pq {
        scheme: ConsensusSchemeId,
        public: Vec<u8>,
    },
}

fn runtime() -> Runtime {
    let mut registry = Registry::new();
    let ty = registry.register_type(&meta_type::<Authority>()).id;
    let mut registry = scale_info::PortableRegistry::from(registry);
    registry.types[ty as usize].ty.path = Path {
        segments: vec!["subtensor_pq_consensus".into(), "PqAuthorityId".into()],
    };
    let mut metadata = RuntimeMetadataV14::new(
        Vec::new(),
        ExtrinsicMetadata {
            ty: meta_type::<()>(),
            version: 4,
            signed_extensions: Vec::new(),
        },
        meta_type::<()>(),
    );
    metadata.types = registry;
    Runtime::parse(
        &RuntimeMetadataPrefixed(META_RESERVED, RuntimeMetadata::V14(metadata)).encode(),
        501,
        1,
        42,
    )
    .unwrap()
}

fn legacy(tag: u8) -> Value {
    Value::record(vec![("Legacy".into(), Value::hex(&[tag; 32]))])
}

#[test]
fn legacy_values_use_standard_derived_enum_scale() {
    let runtime = runtime();
    for tag in [0x00, 0x01, 0x57, 0x80, 0x81, 0x82, 0x83, 0x84, 0x85] {
        let value = legacy(tag);
        let expected = Authority::Legacy([tag; 32]).encode();
        assert_eq!(expected, [vec![0x00], vec![tag; 32]].concat());
        let out = runtime.encode_spec(&TypeSpec::Id(0), &value).unwrap();
        assert_eq!(out, expected);
        let decoded = runtime.decode_spec(&TypeSpec::Id(0), &out, true).unwrap();
        assert_eq!(decoded, value);
        // Raw 32-byte convenience input wraps as Legacy(0x00 || 32B).
        assert_eq!(
            runtime
                .encode_spec(&TypeSpec::Id(0), &Value::Bytes(vec![tag; 32]))
                .unwrap(),
            expected
        );
        // Already-encoded 33-byte Legacy bytes pass through unchanged.
        assert_eq!(
            runtime
                .encode_spec(&TypeSpec::Id(0), &Value::Bytes(expected.clone()))
                .unwrap(),
            expected
        );
    }
}

#[test]
fn all_four_pq_schemes_match_standard_derived_enum_scale_fixtures() {
    let runtime = runtime();
    for (scheme, name, scheme_idx, len) in [
        (
            ConsensusSchemeId::SlhDsaShake128s,
            "SlhDsaShake128s",
            1u8,
            32usize,
        ),
        (ConsensusSchemeId::MlDsa44, "MlDsa44", 2u8, 1_312usize),
        (ConsensusSchemeId::MlDsa65, "MlDsa65", 3u8, 1_952usize),
        (ConsensusSchemeId::MlDsa87, "MlDsa87", 4u8, 2_592usize),
    ] {
        let public = vec![0xa5u8; len];
        let mut expected = vec![0x01, scheme_idx];
        Compact(len as u32).encode_to(&mut expected);
        expected.extend_from_slice(&public);
        assert_eq!(
            expected,
            Authority::Pq {
                scheme,
                public: public.clone(),
            }
            .encode()
        );

        let pq = Value::record(vec![(
            "Pq".into(),
            Value::record(vec![
                ("scheme".into(), Value::str(name)),
                ("public".into(), Value::hex(&public)),
            ]),
        )]);
        let out = runtime.encode_spec(&TypeSpec::Id(0), &pq).unwrap();
        assert_eq!(out, expected);
        assert_eq!(
            runtime.decode_spec(&TypeSpec::Id(0), &out, true).unwrap(),
            pq
        );
        assert_eq!(
            runtime
                .encode_spec(&TypeSpec::Id(0), &Value::Bytes(expected.clone()))
                .unwrap(),
            expected
        );
    }

    // Malformed Value::Bytes inputs fail closed.
    assert!(runtime
        .encode_spec(&TypeSpec::Id(0), &Value::Bytes(vec![]))
        .is_err());
    assert!(runtime
        .encode_spec(&TypeSpec::Id(0), &Value::Bytes(vec![0x82; 1_313]))
        .is_err());
    assert!(runtime
        .encode_spec(&TypeSpec::Id(0), &Value::Bytes(vec![0x01, 5, 0]))
        .is_err());
    assert!(runtime
        .encode_spec(&TypeSpec::Id(0), &Value::Bytes(vec![0x01, 1, 4, 0]))
        .is_err());
}
