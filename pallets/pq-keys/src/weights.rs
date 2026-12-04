//! Placeholder weights only. Benchmark before deployment; real proof cost is unknown.
use frame_support::weights::Weight;

pub trait WeightInfo {
    fn migrate_with_proof(len: u32) -> Weight;
    fn bind_with_ec_signature() -> Weight;
    fn set_ec_frozen() -> Weight;
}

impl WeightInfo for () {
    fn migrate_with_proof(len: u32) -> Weight {
        Weight::from_parts(1_000_000_000, len.into())
    }
    fn bind_with_ec_signature() -> Weight {
        Weight::from_parts(1_000_000_000, 5_500)
    }
    fn set_ec_frozen() -> Weight {
        Weight::from_parts(10_000_000, 0)
    }
}
