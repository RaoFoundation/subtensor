use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sp_core::H256;
use sp_runtime::{AccountId32, MultiSignature, MultiSigner, traits::Verify};

/// New PQ variant index 3. Legacy variants retain MultiSignature's indices 0, 1 and 2.
#[derive(
    Clone, Debug, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub enum SubtensorSignature {
    #[codec(index = 0)]
    Ed25519(sp_core::ed25519::Signature),
    #[codec(index = 1)]
    Sr25519(sp_core::sr25519::Signature),
    #[codec(index = 2)]
    Ecdsa(sp_core::ecdsa::Signature),
    #[codec(index = 3)]
    PqMlDsa65 {
        signer: AccountId32,
        sig: sp_runtime::BoundedVec<u8, sp_runtime::traits::ConstU32<3309>>,
    },
    #[codec(index = 4)]
    P384Rolling {
        pubkey: [u8; 49],
        sig: [u8; 96],
        next: H256,
    },
    #[codec(index = 6)]
    PqSlhDsaShake128s {
        signer: AccountId32,
        sig: sp_runtime::BoundedVec<u8, sp_runtime::traits::ConstU32<7856>>,
    },
    /// First transaction for a commitment; afterwards variant 3 is sufficient.
    #[codec(index = 5)]
    PqMlDsa65Reveal {
        signer: AccountId32,
        pubkey: sp_runtime::BoundedVec<u8, sp_runtime::traits::ConstU32<1952>>,
        sig: sp_runtime::BoundedVec<u8, sp_runtime::traits::ConstU32<3309>>,
    },
    /// Rolling P-384 transition committing to a next commitment with an explicit algorithm tag.
    #[codec(index = 7)]
    P384RollingTransition {
        pubkey: [u8; 49],
        sig: [u8; 96],
        next_alg: u8,
        next_hash: sp_core::H256,
    },
    /// ML-DSA-44 signature for PQ-bound governance/Sudo accounts.
    #[codec(index = 8)]
    PqMlDsa44 {
        signer: AccountId32,
        sig: sp_runtime::BoundedVec<u8, sp_runtime::traits::ConstU32<2420>>,
    },
}

/// Drand's offchain adapter is defined by pallet-drand so that it retains the
/// pallet-specific `drnd` keystore ID. PQ transaction signatures do not imply
/// PQ offchain signing.
impl Verify for SubtensorSignature {
    type Signer = MultiSigner;
    fn verify<L: sp_runtime::traits::Lazy<[u8]>>(&self, msg: L, signer: &AccountId32) -> bool {
        match self {
            Self::Ed25519(sig) => <MultiSignature>::Ed25519(*sig).verify(msg, signer),
            Self::Sr25519(sig) => <MultiSignature>::Sr25519(*sig).verify(msg, signer),
            Self::Ecdsa(sig) => <MultiSignature>::Ecdsa(*sig).verify(msg, signer),
            // Storage is intentionally not read by this context-free trait. The runtime's
            // CheckedExtrinsic performs PQ verification with its configured PqKeyLookup.
            Self::PqMlDsa65 { .. }
            | Self::PqMlDsa44 { .. }
            | Self::PqSlhDsaShake128s { .. }
            | Self::PqMlDsa65Reveal { .. }
            | Self::P384Rolling { .. }
            | Self::P384RollingTransition { .. } => false,
        }
    }
}

impl From<sp_core::ed25519::Signature> for SubtensorSignature {
    fn from(value: sp_core::ed25519::Signature) -> Self {
        Self::Ed25519(value)
    }
}

impl From<sp_core::sr25519::Signature> for SubtensorSignature {
    fn from(value: sp_core::sr25519::Signature) -> Self {
        Self::Sr25519(value)
    }
}

impl TryFrom<SubtensorSignature> for sp_core::sr25519::Signature {
    type Error = ();

    fn try_from(value: SubtensorSignature) -> Result<Self, Self::Error> {
        match value {
            SubtensorSignature::Sr25519(signature) => Ok(signature),
            _ => Err(()),
        }
    }
}

impl From<sp_core::ecdsa::Signature> for SubtensorSignature {
    fn from(value: sp_core::ecdsa::Signature) -> Self {
        Self::Ecdsa(value)
    }
}

impl From<MultiSignature> for SubtensorSignature {
    fn from(value: MultiSignature) -> Self {
        match value {
            MultiSignature::Ed25519(sig) => Self::Ed25519(sig),
            MultiSignature::Sr25519(sig) => Self::Sr25519(sig),
            MultiSignature::Ecdsa(sig) => Self::Ecdsa(sig),
            MultiSignature::Eth(_) => {
                unimplemented!("MultiSignature::Eth is unsupported by SubtensorSignature")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_multi_signature_accepts_classical_variants() {
        let ed = sp_core::ed25519::Signature::from_raw([1u8; 64]);
        let sr = sp_core::sr25519::Signature::from_raw([2u8; 64]);
        let ecdsa = sp_core::ecdsa::Signature::from_raw([3u8; 65]);

        assert_eq!(
            SubtensorSignature::from(MultiSignature::Ed25519(ed)),
            SubtensorSignature::Ed25519(ed)
        );
        assert_eq!(
            SubtensorSignature::from(MultiSignature::Sr25519(sr)),
            SubtensorSignature::Sr25519(sr)
        );
        assert_eq!(
            SubtensorSignature::from(MultiSignature::Ecdsa(ecdsa)),
            SubtensorSignature::Ecdsa(ecdsa)
        );
    }

    #[test]
    #[should_panic(expected = "MultiSignature::Eth is unsupported by SubtensorSignature")]
    fn from_multi_signature_rejects_eth() {
        let eth = sp_core::ecdsa::KeccakSignature::from_raw([4u8; 65]);
        let _ = SubtensorSignature::from(MultiSignature::Eth(eth));
    }
}
