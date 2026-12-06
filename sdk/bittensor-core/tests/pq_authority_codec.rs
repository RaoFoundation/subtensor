#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use bittensor_core::{
    codec::Value,
    runtime::{type_string::TypeSpec, Runtime},
};
use codec::Encode;
use frame_metadata::{
    v14::{ExtrinsicMetadata, RuntimeMetadataV14},
    RuntimeMetadata, RuntimeMetadataPrefixed, META_RESERVED,
};
use scale_info::{meta_type, Path, Registry, TypeInfo};

#[derive(TypeInfo)]
#[allow(dead_code)]
enum Authority {
    Legacy([u8; 32]),
    Pq { scheme: u8, public: Vec<u8> },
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
fn escaped_and_noncolliding_legacy_values_roundtrip() {
    let runtime = runtime();
    for tag in [0x80, 0x81, 0x82, 0x83, 0x84, 0x85, 0x57] {
        let value = legacy(tag);
        let out = runtime.encode_spec(&TypeSpec::Id(0), &value).unwrap();
        let expected = if (0x80..=0x84).contains(&tag) {
            [vec![0x80], vec![tag; 32]].concat()
        } else {
            vec![tag; 32]
        };
        assert_eq!(out, expected);
        let decoded = runtime.decode_spec(&TypeSpec::Id(0), &out, true).unwrap();
        assert_eq!(decoded, value);
    }
}

#[test]
fn pq_and_raw_legacy_values_roundtrip() {
    let runtime = runtime();
    let pq = Value::record(vec![(
        "Pq".into(),
        Value::record(vec![
            ("scheme".into(), Value::str("MlDsa44")),
            ("public".into(), Value::hex(&vec![7; 1312])),
        ]),
    )]);
    let out = runtime.encode_spec(&TypeSpec::Id(0), &pq).unwrap();
    assert_eq!(out, [vec![0x82], vec![7; 1312]].concat());
    assert_eq!(
        runtime.decode_spec(&TypeSpec::Id(0), &out, true).unwrap(),
        pq
    );
    let raw = Value::Bytes(vec![0x84; 32]);
    let out = runtime.encode_spec(&TypeSpec::Id(0), &raw).unwrap();
    assert_eq!(out, [vec![0x80], vec![0x84; 32]].concat());
    let escaped = Value::Bytes(out.clone());
    assert_eq!(
        runtime.encode_spec(&TypeSpec::Id(0), &escaped).unwrap(),
        out
    );
}
