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
    0x53, 0x3b, 0x08, 0x7d, 0xc6, 0xce, 0x93, 0x43, 0xd2, 0x11, 0x62, 0x3e, 0xb9, 0xe0, 0xbc, 0x82,
    0xa3, 0x30, 0x79, 0x14, 0x79, 0xf1, 0xfd, 0xd3, 0x21, 0xdf, 0x19, 0xb2, 0xe8, 0xc4, 0x1a, 0xcc,
];
pub const RISC0_MIGRATION_IMAGE_ID_HEX: &str =
    "533b087dc6ce9343d211623eb9e0bc82a330791479f1fdd321df19b2e8c41acc";

/// Return the wrapped ProgramBinary after checking the embedded guest's pin.
pub fn migration_program_binary() -> Result<Vec<u8>, String> {
    program_binary(MIGRATION_ELF, RISC0_MIGRATION_IMAGE_ID_HEX)
}

pub const LEDGER_SEED_ELF: &[u8] = include_bytes!("../guests/pq-ledger-guest-r0.elf");
pub const EVM_SEED_ELF: &[u8] = include_bytes!("../guests/pq-evm-guest-r0.elf");

pub const RISC0_LEDGER_SEED_IMAGE_ID: [u8; 32] = [
    0x69, 0x7d, 0xec, 0xca, 0x6b, 0x93, 0x3c, 0x3f, 0xa0, 0xb6, 0x33, 0xc4, 0x5a, 0xf4, 0x0b, 0xde,
    0x6a, 0x8c, 0x20, 0xa6, 0x46, 0x24, 0xe1, 0xc4, 0x6d, 0xc5, 0x4f, 0x5b, 0x86, 0x92, 0x9e, 0xf2,
];
pub const RISC0_LEDGER_SEED_IMAGE_ID_HEX: &str =
    "697decca6b933c3fa0b633c45af40bde6a8c20a64624e1c46dc54f5b86929ef2";
pub const RISC0_EVM_SEED_IMAGE_ID: [u8; 32] = [
    0xf8, 0x97, 0xda, 0x54, 0x8b, 0x85, 0x15, 0x41, 0xf8, 0x8c, 0xba, 0xfc, 0x63, 0x59, 0x80, 0xa4,
    0xab, 0xcb, 0x5f, 0x1e, 0x5e, 0x51, 0xb5, 0xd3, 0xe2, 0x67, 0x59, 0x40, 0xb4, 0x55, 0x9d, 0x1d,
];
pub const RISC0_EVM_SEED_IMAGE_ID_HEX: &str =
    "f897da548b851541f88cbafc635980a4abcb5f1e5e51b5d3e2675940b4559d1d";

pub fn seed_program_binary(binary: &str, expected_id: &str) -> Result<Vec<u8>, String> {
    let elf = match binary {
        "pq-ledger-guest-r0" => LEDGER_SEED_ELF,
        "pq-evm-guest-r0" => EVM_SEED_ELF,
        _ => return Err(format!("unknown embedded seed guest {binary}")),
    };
    program_binary(elf, expected_id)
}

fn program_binary(elf: &[u8], expected_id: &str) -> Result<Vec<u8>, String> {
    let program = risc0_binfmt::ProgramBinary::new(elf, risc0_zkos_v1compat::V1COMPAT_ELF).encode();
    let image_id = risc0_binfmt::compute_image_id(&program).map_err(|error| error.to_string())?;
    if image_id.to_string() != expected_id {
        return Err(format!(
            "embedded guest image ID {image_id} differs from pinned {expected_id}"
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
    fn embedded_seed_guests_match_manifest_and_runtime_pins() {
        let Some(manifest) = manifest() else { return };
        let runtime_source = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../pallets/pq-keys/src/risc0.rs"),
        )
        .expect("read seed guest runtime pins");
        for (name, elf, constant, id) in [
            (
                "pq-ledger-guest-r0",
                LEDGER_SEED_ELF,
                "RISC0_LEDGER_SEED_IMAGE_ID",
                RISC0_LEDGER_SEED_IMAGE_ID_HEX,
            ),
            (
                "pq-evm-guest-r0",
                EVM_SEED_ELF,
                "RISC0_EVM_SEED_IMAGE_ID",
                RISC0_EVM_SEED_IMAGE_ID_HEX,
            ),
        ] {
            assert_eq!(
                hex::encode(Sha256::digest(elf)),
                entry(&manifest, name, "sha256")
            );
            assert_eq!(entry(&manifest, name, "runtime_constant"), constant);
            assert_eq!(entry(&manifest, name, "image_id"), id);
            assert!(runtime_source.contains(&format!(
                "pub const {constant}: [u8; 32] = [\n{}",
                id.as_bytes()
                    .chunks(2)
                    .map(|byte| format!("0x{}", std::str::from_utf8(byte).unwrap()))
                    .collect::<Vec<_>>()
                    .chunks(16)
                    .map(|row| format!("    {},", row.join(", ")))
                    .collect::<Vec<_>>()
                    .join("\n")
            )));
            assert!(program_binary(elf, id).is_ok());
        }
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
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../pallets/pq-keys/src/risc0.rs"),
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
