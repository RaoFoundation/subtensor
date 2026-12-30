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
    0xc3, 0x31, 0x51, 0xb7, 0x00, 0x12, 0xdf, 0x87, 0x33, 0x40, 0xfa, 0xe0, 0x1c, 0xd7, 0xbe, 0x80,
    0x8f, 0x8e, 0x80, 0x4d, 0x91, 0x53, 0xee, 0xb9, 0xbe, 0x4f, 0xb7, 0xa3, 0x46, 0x57, 0xea, 0x70,
];
pub const RISC0_MIGRATION_IMAGE_ID_HEX: &str =
    "c33151b70012df873340fae01cd7be808f8e804d9153eeb9be4fb7a34657ea70";

/// Return the wrapped ProgramBinary after checking the embedded guest's pin.
pub fn migration_program_binary() -> Result<Vec<u8>, String> {
    program_binary(MIGRATION_ELF, RISC0_MIGRATION_IMAGE_ID_HEX)
}

pub const LEDGER_SEED_ELF: &[u8] = include_bytes!("../guests/pq-ledger-guest-r0.elf");
pub const EVM_SEED_ELF: &[u8] = include_bytes!("../guests/pq-evm-guest-r0.elf");
pub const MNEMONIC_MIGRATION_ELF: &[u8] = include_bytes!("../guests/pq-mnemonic-guest-r0.elf");

pub const RISC0_LEDGER_SEED_IMAGE_ID: [u8; 32] = [
    0x60, 0x0a, 0x44, 0x60, 0xf5, 0x6d, 0x83, 0xcd, 0xfb, 0x22, 0x25, 0x8e, 0x19, 0x4f, 0xf1, 0x22,
    0x02, 0xae, 0xec, 0xf2, 0xe6, 0xd1, 0x0d, 0x13, 0x4c, 0x74, 0x8c, 0x9a, 0x51, 0xac, 0x1c, 0x37,
];
pub const RISC0_LEDGER_SEED_IMAGE_ID_HEX: &str =
    "600a4460f56d83cdfb22258e194ff12202aeecf2e6d10d134c748c9a51ac1c37";
pub const RISC0_EVM_SEED_IMAGE_ID: [u8; 32] = [
    0x7b, 0xb0, 0xec, 0xdb, 0x32, 0x4d, 0xb9, 0xad, 0x0e, 0x62, 0x16, 0x29, 0x32, 0x2e, 0xb1, 0x14,
    0xdd, 0xb0, 0xbc, 0x82, 0x17, 0x1a, 0xb2, 0xaf, 0xf6, 0x80, 0xe2, 0xd7, 0xde, 0x6c, 0xf3, 0x9d,
];
pub const RISC0_EVM_SEED_IMAGE_ID_HEX: &str =
    "7bb0ecdb324db9ad0e621629322eb114ddb0bc82171ab2aff680e2d7de6cf39d";
pub const RISC0_MNEMONIC_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x29, 0x7f, 0x80, 0xa8, 0xc1, 0x6e, 0x03, 0xa9, 0x62, 0x7b, 0x40, 0x2d, 0xd5, 0xdc, 0x03, 0x6c,
    0x39, 0xaa, 0x12, 0x50, 0xd2, 0xa4, 0xc4, 0x83, 0x51, 0xe6, 0xd4, 0x49, 0xc1, 0x9b, 0xe5, 0xdf,
];
pub const RISC0_MNEMONIC_MIGRATION_IMAGE_ID_HEX: &str =
    "297f80a8c16e03a9627b402dd5dc036c39aa1250d2a4c48351e6d449c19be5df";

pub fn mnemonic_migration_program_binary() -> Result<Vec<u8>, String> {
    program_binary(
        MNEMONIC_MIGRATION_ELF,
        RISC0_MNEMONIC_MIGRATION_IMAGE_ID_HEX,
    )
}

pub fn seed_program_binary(binary: &str, expected_id: &str) -> Result<Vec<u8>, String> {
    let elf = match binary {
        "pq-ledger-guest-r0" => LEDGER_SEED_ELF,
        "pq-evm-guest-r0" => EVM_SEED_ELF,
        "pq-mnemonic-guest-r0" => MNEMONIC_MIGRATION_ELF,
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
            .filter_map(|section| section.split("\n[[").next())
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
            (
                "pq-mnemonic-guest-r0",
                MNEMONIC_MIGRATION_ELF,
                "RISC0_MNEMONIC_MIGRATION_IMAGE_ID",
                RISC0_MNEMONIC_MIGRATION_IMAGE_ID_HEX,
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
                    .map(|byte| format!("0x{}", std::str::from_utf8(byte).expect("ASCII hex pair")))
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
