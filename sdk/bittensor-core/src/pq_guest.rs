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
    0x9f, 0x6c, 0x61, 0x2d, 0xbd, 0x09, 0x23, 0xa2, 0x27, 0xc3, 0xde, 0xc5, 0x3a, 0x2b, 0xc5, 0x87,
    0xf1, 0xe1, 0xee, 0xad, 0xd6, 0x92, 0x73, 0x6c, 0xa0, 0xf3, 0x91, 0x9d, 0x43, 0x77, 0x25, 0x34,
];
pub const RISC0_MIGRATION_IMAGE_ID_HEX: &str =
    "9f6c612dbd0923a227c3dec53a2bc587f1e1eeadd692736ca0f3919d43772534";

/// Return the wrapped ProgramBinary after checking the embedded guest's pin.
pub fn migration_program_binary() -> Result<Vec<u8>, String> {
    program_binary(MIGRATION_ELF, RISC0_MIGRATION_IMAGE_ID_HEX)
}

pub const LEDGER_SEED_ELF: &[u8] = include_bytes!("../guests/pq-ledger-guest-r0.elf");
pub const EVM_SEED_ELF: &[u8] = include_bytes!("../guests/pq-evm-guest-r0.elf");
pub const MNEMONIC_MIGRATION_ELF: &[u8] = include_bytes!("../guests/pq-mnemonic-guest-r0.elf");

pub const RISC0_LEDGER_SEED_IMAGE_ID: [u8; 32] = [
    0x10, 0x46, 0xdb, 0x44, 0x6d, 0x4a, 0xb0, 0x73, 0x0c, 0x93, 0x75, 0x7a, 0x87, 0xb9, 0xe5, 0xad,
    0xb3, 0x2a, 0x0a, 0x22, 0xf6, 0xef, 0xa0, 0x82, 0xf3, 0xb7, 0x44, 0x29, 0xe0, 0xa0, 0x91, 0x27,
];
pub const RISC0_LEDGER_SEED_IMAGE_ID_HEX: &str =
    "1046db446d4ab0730c93757a87b9e5adb32a0a22f6efa082f3b74429e0a09127";
pub const RISC0_EVM_SEED_IMAGE_ID: [u8; 32] = [
    0x0d, 0x36, 0x44, 0xb4, 0x50, 0x79, 0x82, 0x7b, 0x55, 0x29, 0x7c, 0xdf, 0x59, 0xd5, 0xb2, 0x97,
    0xef, 0xee, 0xcd, 0x32, 0x60, 0x24, 0x0c, 0xa7, 0x4a, 0xde, 0xa3, 0x7e, 0xb9, 0x1b, 0x30, 0x95,
];
pub const RISC0_EVM_SEED_IMAGE_ID_HEX: &str =
    "0d3644b45079827b55297cdf59d5b297efeecd3260240ca74adea37eb91b3095";
pub const RISC0_MNEMONIC_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x31, 0x86, 0xd2, 0x1a, 0x71, 0x1e, 0x90, 0xe5, 0x4d, 0xfa, 0xf4, 0x48, 0xf0, 0xb1, 0x33, 0xac,
    0xfe, 0x79, 0xbc, 0x49, 0xdd, 0xff, 0x67, 0xc0, 0xea, 0x79, 0x08, 0x5e, 0x32, 0xbf, 0xc9, 0xce,
];
pub const RISC0_MNEMONIC_MIGRATION_IMAGE_ID_HEX: &str =
    "3186d21a711e90e54dfaf448f0b133acfe79bc49ddff67c0ea79085e32bfc9ce";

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
