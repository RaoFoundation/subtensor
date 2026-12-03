//! Export versioned SCALE runtime metadata directly from a compiled runtime WASM blob.
//!
//! Executes `Core_version`, `Metadata_metadata_versions`, and
//! `Metadata_metadata_at_version` against the exact WASM file being released so
//! downstream code generators and compatibility checks consume metadata derived
//! from the published runtime artifact rather than a separate build or live RPC.

use crate::cli::ExportWasmMetadataCmd;
use crate::client::HostFunctions;
use frame_support::pallet_prelude::{Decode, Encode};
use sc_executor::{RuntimeVersion, WasmExecutor};
use sp_core::OpaqueMetadata;
use sp_core::hashing::{blake2_256, sha2_256};
use sp_core::traits::{CallContext, CodeExecutor, FetchRuntimeCode, RuntimeCode};
use sp_io::TestExternalities;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Magic header (`0x6174_656d` little-endian) of SCALE-encoded `RuntimeMetadataPrefixed`.
const METADATA_MAGIC: &[u8; 4] = b"meta";

/// Manifest schema kind identifier for `metadata-manifest.json`.
pub const MANIFEST_KIND: &str = "runtime-metadata-manifest";

/// Single exported metadata version entry in `metadata-manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MetadataFileEntry {
    /// Asset filename (for example `metadata-v15.scale`).
    pub file: String,
    /// Metadata format version number (`15`, `16`, ...).
    pub version: u32,
    /// Raw byte length of the unwrapped `RuntimeMetadataPrefixed` SCALE payload.
    pub bytes: usize,
    /// Lowercase hex-encoded SHA-256 checksum of the raw `.scale` file.
    pub sha256: String,
}

/// Machine-readable manifest written to `metadata-manifest.json` alongside the `.scale` files.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MetadataManifest {
    /// Fixed schema discriminator (`"runtime-metadata-manifest"`).
    pub kind: String,
    /// Runtime `spec_version` reported by the WASM's `Core_version` export.
    pub spec_version: u32,
    /// Runtime `spec_name` reported by the WASM's `Core_version` export.
    pub spec_name: String,
    /// Runtime `impl_version` reported by the WASM's `Core_version` export.
    pub impl_version: u32,
    /// Runtime `transaction_version` reported by the WASM's `Core_version` export.
    pub transaction_version: u32,
    /// Optional 40-char lowercase Git commit SHA associated with the build.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Lowercase hex-encoded SHA-256 digest of the input WASM bytes.
    pub wasm_sha256: String,
    /// `0x`-prefixed lowercase hex-encoded BLAKE2b-256 digest (`:code` hash) of the input WASM.
    pub wasm_code_hash: String,
    /// Exported metadata assets keyed by `v<version>` (for example `v15`, `v16`).
    pub metadata: BTreeMap<String, MetadataFileEntry>,
}

struct SliceCodeFetcher<'a>(&'a [u8]);

impl FetchRuntimeCode for SliceCodeFetcher<'_> {
    fn fetch_runtime_code(&self) -> Option<Cow<'_, [u8]>> {
        Some(Cow::Borrowed(self.0))
    }
}

fn validate_commit(commit: &str) -> Result<String, String> {
    let valid = commit.len() == 40
        && commit
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !valid {
        return Err(format!(
            "commit must be a 40-character lowercase hex Git SHA, got {commit:?}"
        ));
    }
    Ok(commit.to_string())
}

fn decode_exact<T: Decode>(bytes: &[u8], label: &str) -> Result<T, String> {
    let mut slice = bytes;
    let value = T::decode(&mut slice).map_err(|e| format!("failed to decode {label}: {e}"))?;
    if !slice.is_empty() {
        return Err(format!("{label} has {} trailing byte(s)", slice.len()));
    }
    Ok(value)
}

fn validate_metadata_payload(version: u32, raw: &[u8]) -> Result<(), String> {
    let expected_version = u8::try_from(version)
        .map_err(|_| format!("metadata version {version} exceeds u8 range"))?;
    if raw.get(..4) != Some(METADATA_MAGIC.as_slice()) {
        return Err(format!(
            "metadata V{version} does not start with SCALE 'meta' magic header"
        ));
    }
    if raw.get(4).copied() != Some(expected_version) {
        return Err(format!(
            "metadata V{version} header version byte {:?} does not match {expected_version}",
            raw.get(4)
        ));
    }
    if raw.len() <= 5 {
        return Err(format!("metadata V{version} payload is unexpectedly empty"));
    }
    Ok(())
}

/// Execute `Core_version` and `Metadata_metadata_at_version` on `wasm_bytes` and
/// write `metadata-v<N>.scale` plus `metadata-manifest.json` into `out_dir`.
pub fn export_from_wasm_bytes(
    wasm_bytes: &[u8],
    out_dir: &Path,
    versions: &[u32],
    commit: Option<&str>,
    expected_spec_version: Option<u32>,
) -> Result<MetadataManifest, String> {
    if wasm_bytes.is_empty() {
        return Err("runtime WASM file is empty".to_string());
    }
    if versions.is_empty() {
        return Err("at least one metadata version must be requested".to_string());
    }
    let commit = commit.map(validate_commit).transpose()?;

    let mut unique_versions = Vec::with_capacity(versions.len());
    for &version in versions {
        if unique_versions.contains(&version) {
            return Err(format!("duplicate metadata version requested: {version}"));
        }
        unique_versions.push(version);
    }

    let wasm_sha256 = hex::encode(sha2_256(wasm_bytes));
    let wasm_code_hash_bytes = blake2_256(wasm_bytes);
    let wasm_code_hash = format!("0x{}", hex::encode(wasm_code_hash_bytes));

    let executor = WasmExecutor::<HostFunctions>::builder()
        .with_allow_missing_host_functions(true)
        .build();
    let fetcher = SliceCodeFetcher(wasm_bytes);
    let runtime_code = RuntimeCode {
        code_fetcher: &fetcher,
        heap_pages: None,
        hash: wasm_code_hash_bytes.to_vec(),
    };

    let mut ext = TestExternalities::default();
    let mut overlay = ext.ext();

    let (version_res, _) = executor.call(
        &mut overlay,
        &runtime_code,
        "Core_version",
        &[],
        CallContext::Offchain,
    );
    let version_bytes = version_res.map_err(|e| format!("Core_version call failed: {e}"))?;
    let runtime_version: RuntimeVersion = decode_exact(&version_bytes, "Core_version result")?;

    if let Some(expected) = expected_spec_version
        && runtime_version.spec_version != expected
    {
        return Err(format!(
            "WASM spec_version {} does not match expected {expected}",
            runtime_version.spec_version
        ));
    }

    let (versions_res, _) = executor.call(
        &mut overlay,
        &runtime_code,
        "Metadata_metadata_versions",
        &[],
        CallContext::Offchain,
    );
    let versions_bytes =
        versions_res.map_err(|e| format!("Metadata_metadata_versions call failed: {e}"))?;
    let supported_versions: Vec<u32> =
        decode_exact(&versions_bytes, "Metadata_metadata_versions result")?;

    for &version in &unique_versions {
        if !supported_versions.contains(&version) {
            return Err(format!(
                "runtime WASM does not advertise metadata V{version} (supported: {supported_versions:?})"
            ));
        }
    }

    fs::create_dir_all(out_dir)
        .map_err(|e| format!("failed to create output dir {}: {e}", out_dir.display()))?;

    let mut metadata_entries = BTreeMap::new();
    for version in unique_versions {
        let encoded_arg = version.encode();
        let (meta_res, _) = executor.call(
            &mut overlay,
            &runtime_code,
            "Metadata_metadata_at_version",
            &encoded_arg,
            CallContext::Offchain,
        );
        let meta_bytes = meta_res
            .map_err(|e| format!("Metadata_metadata_at_version({version}) call failed: {e}"))?;
        let opaque: OpaqueMetadata = decode_exact::<Option<OpaqueMetadata>>(
            &meta_bytes,
            &format!("Metadata_metadata_at_version({version}) result"),
        )?
        .ok_or_else(|| {
            format!("Metadata_metadata_at_version({version}) returned None for this WASM")
        })?;
        let raw: &[u8] = &opaque;
        validate_metadata_payload(version, raw)?;

        let file = format!("metadata-v{version}.scale");
        let file_path = out_dir.join(&file);
        fs::write(&file_path, raw)
            .map_err(|e| format!("failed to write {}: {e}", file_path.display()))?;

        let sha256 = hex::encode(sha2_256(raw));
        metadata_entries.insert(
            format!("v{version}"),
            MetadataFileEntry {
                file,
                version,
                bytes: raw.len(),
                sha256,
            },
        );
    }

    let manifest = MetadataManifest {
        kind: MANIFEST_KIND.to_string(),
        spec_version: runtime_version.spec_version,
        spec_name: runtime_version.spec_name.to_string(),
        impl_version: runtime_version.impl_version,
        transaction_version: runtime_version.transaction_version,
        commit,
        wasm_sha256,
        wasm_code_hash,
        metadata: metadata_entries,
    };

    let manifest_path = out_dir.join("metadata-manifest.json");
    let mut json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("failed to serialize metadata manifest: {e}"))?;
    json.push('\n');
    fs::write(&manifest_path, json)
        .map_err(|e| format!("failed to write {}: {e}", manifest_path.display()))?;

    Ok(manifest)
}

/// Entrypoint for `node-subtensor export-wasm-metadata`.
pub fn run(cmd: &ExportWasmMetadataCmd) -> sc_cli::Result<()> {
    let wasm_bytes = fs::read(&cmd.wasm).map_err(|e| {
        sc_cli::Error::Application(format!("failed to read {}: {e}", cmd.wasm.display()).into())
    })?;
    let manifest = export_from_wasm_bytes(
        &wasm_bytes,
        &cmd.out_dir,
        &cmd.versions,
        cmd.commit.as_deref(),
        cmd.expected_spec_version,
    )
    .map_err(|e| sc_cli::Error::Application(e.into()))?;

    println!(
        "Exported runtime metadata for {} spec_version={} (wasm sha256={}, code_hash={})",
        manifest.spec_name, manifest.spec_version, manifest.wasm_sha256, manifest.wasm_code_hash
    );
    for entry in manifest.metadata.values() {
        println!(
            "  {} (V{}): {} bytes, sha256={}",
            entry.file, entry.version, entry.bytes, entry.sha256
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_validation_requires_lowercase_40_hex() {
        let valid = "850f2755bb05a3851f948489f0ab27b0645cebce";
        assert_eq!(validate_commit(valid), Ok(valid.to_string()));
        assert!(validate_commit("850F2755BB05A3851F948489F0AB27B0645CEBCE").is_err());
        assert!(validate_commit("850f2755").is_err());
        assert!(validate_commit("").is_err());
    }

    #[test]
    fn payload_validation_checks_magic_version_and_body() {
        assert!(validate_metadata_payload(15, b"meta\x0f\x01").is_ok());
        assert!(validate_metadata_payload(16, b"meta\x10\x01").is_ok());
        assert!(validate_metadata_payload(15, b"meta\x10\x01").is_err());
        assert!(validate_metadata_payload(15, b"nope\x0f\x01").is_err());
        assert!(validate_metadata_payload(15, b"meta\x0f").is_err());
        assert!(validate_metadata_payload(15, b"").is_err());
    }

    #[test]
    fn rejects_empty_wasm_or_duplicate_versions() {
        let out_dir = std::env::temp_dir().join("subtensor-export-metadata-empty-test");
        assert!(export_from_wasm_bytes(&[], &out_dir, &[15, 16], None, None).is_err());
        assert!(export_from_wasm_bytes(b"not-wasm", &out_dir, &[], None, None).is_err());
        assert!(export_from_wasm_bytes(b"not-wasm", &out_dir, &[15, 15], None, None).is_err());
        assert!(export_from_wasm_bytes(b"not-wasm", &out_dir, &[15], Some("bad"), None).is_err());
    }
}
