use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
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
}

/// Sr25519 offchain signing for `SigningTypes` using `SubtensorSignature`.
/// Drand has no PQ offchain signing protocol; it uses this classical adapter.
pub struct Sr25519AppCrypto;

impl frame_system::offchain::AppCrypto<MultiSigner, SubtensorSignature> for Sr25519AppCrypto {
    type RuntimeAppPublic = sp_runtime::app_crypto::sr25519::AppPublic;
    type GenericSignature = sp_core::sr25519::Signature;
    type GenericPublic = sp_core::sr25519::Public;
}

impl Verify for SubtensorSignature {
    type Signer = MultiSigner;
    fn verify<L: sp_runtime::traits::Lazy<[u8]>>(&self, msg: L, signer: &AccountId32) -> bool {
        match self {
            Self::Ed25519(sig) => <MultiSignature>::Ed25519(*sig).verify(msg, signer),
            Self::Sr25519(sig) => <MultiSignature>::Sr25519(*sig).verify(msg, signer),
            Self::Ecdsa(sig) => <MultiSignature>::Ecdsa(*sig).verify(msg, signer),
            // Storage is intentionally not read by this context-free trait. The runtime's
            // CheckedExtrinsic performs PQ verification with its configured PqKeyLookup.
            Self::PqMlDsa65 { .. } => false,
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
        }
    }
}
