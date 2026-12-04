//! Placeholder weights only. TODO: benchmark the no_std RISC Zero verifier in the Wasm runtime;
//! unsigned migrations pay no fee, so their per-block cap is the spam control.
use frame_support::weights::Weight;

pub trait WeightInfo {
    fn migrate_with_proof(len: u32) -> Weight;
    fn bind_with_ec_signature() -> Weight;
    fn set_ec_frozen() -> Weight;
}

impl WeightInfo for () {
    fn migrate_with_proof(len: u32) -> Weight {
        // Provisional block-fit placeholder: four 256 KiB proofs total about 2.63 seconds.
        // This is not a measured Substrate weight and must be replaced before activation.
        Weight::from_parts(
            u64::from(len)
                .saturating_mul(2_500)
                .saturating_add(2_000_000_000),
            len.into(),
        )
    }
    fn bind_with_ec_signature() -> Weight {
        Weight::from_parts(1_000_000_000, 5_500)
    }
    fn set_ec_frozen() -> Weight {
        Weight::from_parts(10_000_000, 0)
    }
}
