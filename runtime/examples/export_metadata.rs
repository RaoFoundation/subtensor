//! Export native-runtime metadata for SDK generation and protocol inspection.
//!
//! `SKIP_WASM_BUILD=1 cargo run -p node-subtensor-runtime --example export_metadata -- /tmp/subtensor-metadata.scale`
//! This exports the current production configuration, without running a node.
//! The pre-push gate still checks bindings against a freshly built release node.

use node_subtensor_runtime::{VERSION, hashed_extrinsic};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::env::args_os().nth(1).ok_or(
        "usage: cargo run -p node-subtensor-runtime --example export_metadata -- <output.scale> [version=15]",
    )?;
    let version = std::env::args()
        .nth(2)
        .map(|value| value.parse::<u32>())
        .transpose()?
        .unwrap_or(15);
    let metadata = hashed_extrinsic::metadata_at_version(version)
        .ok_or("runtime does not support the requested metadata version")?;
    std::fs::write(&output, &*metadata)?;
    println!(
        "Exported metadata V{version}: spec_version={}, transaction_version={}, ss58_format=42",
        VERSION.spec_version, VERSION.transaction_version,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use codec::Decode;
    use frame_metadata::{RuntimeMetadata, RuntimeMetadataPrefixed};

    use super::*;

    fn metadata(version: u32) -> RuntimeMetadata {
        let bytes = hashed_extrinsic::metadata_at_version(version).unwrap();
        RuntimeMetadataPrefixed::decode(&mut &bytes[..]).unwrap().1
    }

    #[test]
    fn legacy_metadata_keeps_legacy_extension_layout() {
        let RuntimeMetadata::V14(v14) = metadata(14) else {
            panic!("expected V14")
        };
        let RuntimeMetadata::V15(v15) = metadata(15) else {
            panic!("expected V15")
        };
        let v14_extensions: Vec<_> = v14
            .extrinsic
            .signed_extensions
            .iter()
            .map(|ext| ext.identifier.as_str())
            .collect();
        let v15_extensions: Vec<_> = v15
            .extrinsic
            .signed_extensions
            .iter()
            .map(|ext| ext.identifier.as_str())
            .collect();
        assert_eq!(v14_extensions, v15_extensions);
        assert!(!v15_extensions.contains(&"AuthorizeHashedAccount"));
        assert_eq!(v14.extrinsic.version, 4);
        assert_eq!(v15.extrinsic.version, 4);
        assert!(
            v15.pallets
                .iter()
                .any(|pallet| pallet.name == "HashedAccounts")
        );
    }

    #[test]
    fn direct_authorization_does_not_add_a_call_or_extension() {
        let RuntimeMetadata::V15(v15) = metadata(15) else {
            panic!("v15")
        };
        let pallet = v15
            .pallets
            .iter()
            .find(|p| p.name == "HashedAccounts")
            .unwrap();
        let calls = v15
            .types
            .resolve(pallet.calls.as_ref().unwrap().ty.id)
            .unwrap();
        let scale_info::TypeDef::Variant(calls) = &calls.type_def else {
            panic!("calls")
        };
        assert!(
            calls
                .variants
                .iter()
                .all(|v| !["execute", "submit"].contains(&v.name.as_str()))
        );
        let RuntimeMetadata::V16(v16) = metadata(16) else {
            panic!("v16")
        };
        assert!(
            !v16.extrinsic
                .transaction_extensions_by_version
                .contains_key(&1)
        );
        assert!(
            !v16.extrinsic
                .transaction_extensions_by_version
                .contains_key(&2)
        );
        // Neither proof size is a large fixed-array metadata type anymore.
        assert!(!v16.types.types.iter().any(|t| matches!(&t.ty.type_def,
            scale_info::TypeDef::Array(a) if a.len == 3309)));
    }

    #[test]
    fn selective_metagraph_indices_are_discoverable_in_v15_and_v16_metadata() {
        use pallet_subtensor::rpc_info::metagraph::SelectiveMetagraphIndex;

        let check_api_and_types =
            |version: u32,
             types: &scale_info::PortableRegistry,
             api_methods: &[(&str, Vec<u32>, u32)]| {
                let mut by_name = std::collections::BTreeMap::new();
                for (name, inputs, output) in api_methods {
                    by_name.insert(*name, (inputs.as_slice(), *output));
                }
                // Existing numeric methods are preserved.
                assert!(by_name.contains_key("get_selective_metagraph"));
                assert!(by_name.contains_key("get_selective_mechagraph"));
                // Discovery + typed methods are exposed.
                assert!(by_name.contains_key("get_selective_metagraph_fields"));
                let (meta_inputs, _) = by_name
                    .get("get_selective_metagraph_v2")
                    .expect("get_selective_metagraph_v2 missing");
                let (mecha_inputs, _) = by_name
                    .get("get_selective_mechagraph_v2")
                    .expect("get_selective_mechagraph_v2 missing");
                assert_eq!(meta_inputs.len(), 2);
                assert_eq!(mecha_inputs.len(), 3);

                // Follow Vec<SelectiveMetagraphIndex> from both typed method signatures.
                for vec_ty_id in [meta_inputs[1], mecha_inputs[2]] {
                    let vec_ty = types.resolve(vec_ty_id).unwrap();
                    let scale_info::TypeDef::Sequence(seq) = &vec_ty.type_def else {
                        panic!("V{version}: expected Vec<SelectiveMetagraphIndex> sequence type");
                    };
                    let enum_ty = types.resolve(seq.type_param.id).unwrap();
                    assert_eq!(
                        enum_ty.path.ident().as_deref(),
                        Some("SelectiveMetagraphIndex"),
                        "V{version}: unexpected selector enum ident"
                    );
                    let scale_info::TypeDef::Variant(variants) = &enum_ty.type_def else {
                        panic!("V{version}: SelectiveMetagraphIndex must be a variant type");
                    };
                    assert_eq!(
                        variants.variants.len(),
                        SelectiveMetagraphIndex::ALL.len(),
                        "V{version}: variant count mismatch"
                    );
                    for (pos, &selector) in SelectiveMetagraphIndex::ALL.iter().enumerate() {
                        let variant = &variants.variants[pos];
                        assert_eq!(
                            u16::from(variant.index),
                            selector.as_index(),
                            "V{version}: variant {} index mismatch",
                            variant.name
                        );
                    }
                }
            };

        let RuntimeMetadata::V15(v15) = metadata(15) else {
            panic!("expected V15")
        };
        let v15_api = v15
            .apis
            .iter()
            .find(|api| api.name == "SubnetInfoRuntimeApi")
            .unwrap();
        let v15_methods: Vec<_> = v15_api
            .methods
            .iter()
            .map(|m| {
                (
                    m.name.as_str(),
                    m.inputs.iter().map(|i| i.ty.id).collect::<Vec<_>>(),
                    m.output.id,
                )
            })
            .collect();
        check_api_and_types(15, &v15.types, &v15_methods);

        let RuntimeMetadata::V16(v16) = metadata(16) else {
            panic!("expected V16")
        };
        let v16_api = v16
            .apis
            .iter()
            .find(|api| api.name == "SubnetInfoRuntimeApi")
            .unwrap();
        let v16_methods: Vec<_> = v16_api
            .methods
            .iter()
            .map(|m| {
                (
                    m.name.as_str(),
                    m.inputs.iter().map(|i| i.ty.id).collect::<Vec<_>>(),
                    m.output.id,
                )
            })
            .collect();
        check_api_and_types(16, &v16.types, &v16_methods);
    }
}
