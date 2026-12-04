use crate::PqScheme;

/// A proof verifier must include all public inputs in its transcript.
pub trait MigrationProofVerifier {
    fn verify(
        address: &[u8; 32],
        scheme: PqScheme,
        pq_public: &[u8],
        genesis_hash: &[u8; 32],
        proof: &[u8],
    ) -> bool;
}

/// Production fail-closed implementation. This cannot be used for migration.
pub struct DisabledVerifier;
impl MigrationProofVerifier for DisabledVerifier {
    fn verify(_: &[u8; 32], _: PqScheme, _: &[u8], _: &[u8; 32], _: &[u8]) -> bool {
        false
    }
}

/// Test-only interface checker. This is deliberately absent from production builds.
#[cfg(any(test, feature = "runtime-benchmarks"))]
pub struct MockVerifier;
#[cfg(any(test, feature = "runtime-benchmarks"))]
impl MigrationProofVerifier for MockVerifier {
    fn verify(_: &[u8; 32], _: PqScheme, _: &[u8], _: &[u8; 32], proof: &[u8]) -> bool {
        proof == b"valid mock migration proof"
    }
}
