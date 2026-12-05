//! Reproducibly built, shipped PQ migration guest.
//!
//! The checked-in bytes are a plain user ELF. Wrapping them in the v1
//! compatibility kernel and computing the image ID require no prover or RISC
//! Zero toolchain, including in portable/wasm builds.

pub use risc0_binfmt;
pub use risc0_zkos_v1compat;

/// Docker-built ELF recorded in `tools/pq-migration-prover/guests.toml`.
pub const MIGRATION_ELF: &[u8] = include_bytes!("../guests/pq-guest-r0.elf");

pub const RISC0_MIGRATION_IMAGE_ID: [u8; 32] = [
    0xf4, 0x96, 0x12, 0x42, 0xba, 0xbd, 0xd5, 0x4d, 0xb5, 0xad, 0xd0, 0xaa, 0x62, 0x6d, 0x7a, 0x7f,
    0xd7, 0x52, 0x50, 0x7e, 0x06, 0xde, 0x03, 0x30, 0x2d, 0x22, 0xe5, 0x0d, 0x53, 0x2b, 0x01, 0xbc,
];
pub const RISC0_MIGRATION_IMAGE_ID_HEX: &str =
    "f4961242babdd54db5add0aa626d7a7fd752507e06de03302d22e50d532b01bc";

/// Return the wrapped ProgramBinary after checking the embedded guest's pin.
pub fn migration_program_binary() -> Result<Vec<u8>, String> {
    let program =
        risc0_binfmt::ProgramBinary::new(MIGRATION_ELF, risc0_zkos_v1compat::V1COMPAT_ELF).encode();
    let image_id = risc0_binfmt::compute_image_id(&program).map_err(|error| error.to_string())?;
    if image_id.to_string() != RISC0_MIGRATION_IMAGE_ID_HEX {
        return Err(format!(
            "embedded guest image ID {image_id} differs from pinned {RISC0_MIGRATION_IMAGE_ID_HEX}"
        ));
    }
    Ok(program)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::{fs, path::Path};

    use sha2::{Digest, Sha256};

    use super::*;

    fn manifest() -> Option<String> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tools/pq-migration-prover/guests.toml");
        fs::read_to_string(path).ok()
    }

    fn entry<'a>(manifest: &'a str, name: &str, field: &str) -> &'a str {
        let guest = manifest
            .split("[[guest]]")
            .find(|guest| guest.contains(&format!("name = \"{name}\"")))
            .expect("pq-guest-r0 manifest row");
        guest
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix(&format!("{field} = \""))?
                    .strip_suffix('"')
            })
            .expect("guest manifest field")
    }

    #[test]
    fn embedded_guest_has_pinned_image_id() {
        assert_eq!(
            hex::encode(RISC0_MIGRATION_IMAGE_ID),
            RISC0_MIGRATION_IMAGE_ID_HEX
        );
        assert!(migration_program_binary().is_ok());
    }

    #[test]
    fn embedded_guest_matches_manifest_and_runtime_pin() {
        let Some(manifest) = manifest() else {
            // Standalone packages intentionally exclude repository-only pin sources.
            return;
        };
        let sha256 = hex::encode(Sha256::digest(MIGRATION_ELF));
        assert_eq!(sha256, entry(&manifest, "pq-guest-r0", "sha256"));
        assert_eq!(
            entry(&manifest, "pq-guest-r0", "embedded_file"),
            "sdk/bittensor-core/guests/pq-guest-r0.elf"
        );
        assert_eq!(
            entry(&manifest, "pq-guest-r0", "runtime_constant"),
            "RISC0_MIGRATION_IMAGE_ID"
        );
        assert_eq!(
            entry(&manifest, "pq-guest-r0", "image_id"),
            RISC0_MIGRATION_IMAGE_ID_HEX
        );
        assert_eq!(
            hex::encode(RISC0_MIGRATION_IMAGE_ID),
            RISC0_MIGRATION_IMAGE_ID_HEX
        );

        let runtime_source = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../pallets/pq-keys/src/proof.rs"),
        )
        .expect("read runtime guest pin");
        let runtime_pin = runtime_source
            .split("pub const RISC0_MIGRATION_IMAGE_ID: [u8; 32] = [")
            .nth(1)
            .and_then(|tail| tail.split(']').next())
            .expect("runtime image ID array")
            .split(',')
            .filter_map(|value| {
                let value = value.trim();
                (!value.is_empty()).then(|| {
                    u8::from_str_radix(value.strip_prefix("0x").expect("hex byte"), 16)
                        .expect("valid runtime image ID byte")
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(runtime_pin, RISC0_MIGRATION_IMAGE_ID);
        assert!(migration_program_binary().is_ok());
    }
}
