//! Standard signed-v4 framing for both ordinary and rotating accounts.
//! No call is intercepted or rewritten while decoding.
use crate::{
    AccountId, Address, ChainContext, Runtime, RuntimeCall, Signature, TxExtension,
    hashed_auth::{AccountAuthorization, AccountTxExtension},
    small_order::is_small_order_ed25519_encoding,
};
use codec::{
    Compact, CountedInput, Decode, DecodeLimit, DecodeWithMemTracking, Encode, Input,
    MemTrackingInput,
};
use fp_self_contained::SelfContainedCall;
use frame_support::{
    dispatch::{DispatchInfo, GetDispatchInfo},
    traits::{InherentBuilder, SignedTransactionBuilder},
};
use pallet_pq_keys::WeightInfo as _;
use scale_info::{Type, TypeInfo};
use sp_core::H160;
#[allow(deprecated)]
use sp_runtime::traits::ValidateUnsigned;
use sp_runtime::{
    OpaqueExtrinsic, Weight,
    generic::{self, ExtrinsicFormat, Preamble},
    traits::{
        Applyable, Checkable, DispatchInfoOf, ExtrinsicCall, ExtrinsicLike, ExtrinsicMetadata,
        LazyExtrinsic, PostDispatchInfoOf, TransactionExtension, Verify,
    },
    transaction_validity::{
        InvalidTransaction, TransactionSource, TransactionValidity, TransactionValidityError,
    },
};
use subtensor_hashed::SignerAddress;
pub type LegacyUnchecked =
    fp_self_contained::UncheckedExtrinsic<Address, RuntimeCall, Signature, AccountTxExtension>;
type LegacyChecked =
    fp_self_contained::CheckedExtrinsic<AccountId, RuntimeCall, AccountTxExtension, H160>;
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UncheckedExtrinsic {
    Legacy(LegacyUnchecked),
}
impl UncheckedExtrinsic {
    pub fn new_signed(
        call: RuntimeCall,
        address: Address,
        signature: Signature,
        extension: TxExtension,
    ) -> Self {
        let mut extension: AccountTxExtension = extension.into();
        if let Address::Raw(bytes) = &address {
            extension.1 = AccountAuthorization::from_bytes(bytes).ok();
        }
        Self::Legacy(LegacyUnchecked::new_signed(
            call, address, signature, extension,
        ))
    }
    pub fn new_bare(call: RuntimeCall) -> Self {
        Self::Legacy(LegacyUnchecked::new_bare(call))
    }
    pub fn into_call(self) -> RuntimeCall {
        let Self::Legacy(xt) = self;
        xt.0.function
    }
}
pub fn metadata_at_version(version: u32) -> Option<sp_core::OpaqueMetadata> {
    Runtime::metadata_at_version(version)
}
impl Encode for UncheckedExtrinsic {
    fn encode(&self) -> alloc::vec::Vec<u8> {
        let Self::Legacy(xt) = self;
        xt.encode()
    }
}
fn decode_call<I: Input>(input: &mut I) -> Result<RuntimeCall, codec::Error> {
    // The upstream extrinsic decoder bounds allocations; Executive separately
    // bounds depth when re-decoding a transaction. Also protect direct Decode
    // and serde entry points before they reach Executive. Both wrappers forward
    // the caller's tracking hooks, preserving any stricter enclosing limits.
    let mut input = MemTrackingInput::new(input, 16 * 1024 * 1024 + 1);
    RuntimeCall::decode_with_depth_limit(frame_support::MAX_EXTRINSIC_DEPTH, &mut input)
}

/// Recognized PQ proof sizes for bounded signer decoding. Exact length alone
/// does not establish a valid profile, carrier, or signature.
pub const fn is_post_quantum_proof_len(len: usize) -> bool {
    matches!(
        len,
        subtensor_hashed::mldsa::SignerAddress::ENCODED_LEN
            | subtensor_hashed::falcon::PROOF_LEN_512
            | subtensor_hashed::falcon::PROOF_LEN_1024
    )
}

// Bound the variable-length signer before allocation or signature recovery.
fn decode_address<I: Input>(input: &mut I) -> Result<Address, codec::Error> {
    match input.read_byte()? {
        0 => Ok(Address::Id(Decode::decode(input)?)),
        1 => {
            Compact::<()>::decode(input)?;
            Ok(Address::Index(()))
        }
        2 => {
            let len = Compact::<u32>::decode(input)?.0;
            if len != SignerAddress::ENCODED_LEN as u32 && !is_post_quantum_proof_len(len as usize)
            {
                return Err("Invalid hashed signer address length".into());
            }
            input.on_before_alloc_mem(len as usize)?;
            let mut bytes = alloc::vec![0u8; len as usize];
            input.read(&mut bytes)?;
            AccountAuthorization::from_bytes(&bytes)?;
            Ok(Address::Raw(bytes))
        }
        3 => Ok(Address::Address32(Decode::decode(input)?)),
        4 => Ok(Address::Address20(Decode::decode(input)?)),
        _ => Err("Invalid address variant".into()),
    }
}

/// Exact payload shared with the SDK: no call wrapper or extra wire fields.
pub fn signing_hash(
    address: &SignerAddress,
    call: &RuntimeCall,
    extension: &TxExtension,
) -> Result<[u8; 32], TransactionValidityError> {
    let payload = (call, extension, extension.implicit()?);
    address
        .signing_hash_encoded(&payload)
        .ok_or_else(|| InvalidTransaction::ExhaustsResources.into())
}

impl UncheckedExtrinsic {
    fn decode_body<I: Input>(input: &mut I) -> Result<Self, codec::Error> {
        let preamble = match input.read_byte()? {
            0x84 => {
                let address = decode_address(input)?;
                let signature = Signature::decode(input)?;
                let mut extension = AccountTxExtension::decode(input)?;
                if let Address::Raw(bytes) = &address {
                    extension.1 = Some(AccountAuthorization::from_bytes(bytes)?);
                }
                Preamble::Signed(address, signature, extension)
            }
            version @ (4 | 5) => Preamble::Bare(version),
            0x45 => {
                if input.read_byte()? != 0 {
                    return Err("Unsupported transaction extension version".into());
                }
                Preamble::General(sp_runtime::traits::ExtensionVariant::V0(
                    AccountTxExtension::decode(input)?,
                ))
            }
            _ => return Err("Invalid extrinsic format".into()),
        };
        let function = decode_call(input)?;
        Ok(Self::Legacy(
            generic::UncheckedExtrinsic::from_parts(function, preamble).into(),
        ))
    }
}

impl Decode for UncheckedExtrinsic {
    fn decode<I: Input>(input: &mut I) -> Result<Self, codec::Error> {
        let expected: Compact<u32> = Decode::decode(input)?;
        let mut input = CountedInput::new(input);
        let xt = Self::decode_body(&mut input)?;
        if input.count() != u64::from(expected.0) {
            return Err("Invalid extrinsic length prefix".into());
        }
        Ok(xt)
    }
}

impl LazyExtrinsic for UncheckedExtrinsic {
    fn decode_unprefixed(mut data: &[u8]) -> Result<Self, codec::Error> {
        let xt = Self::decode_body(&mut data)?;
        if !data.is_empty() {
            return Err("Invalid extrinsic length prefix".into());
        }
        Ok(xt)
    }
}
impl DecodeWithMemTracking for UncheckedExtrinsic {}
impl TypeInfo for UncheckedExtrinsic {
    type Identity = Self;
    fn type_info() -> Type {
        LegacyUnchecked::type_info()
    }
}
impl ExtrinsicLike for UncheckedExtrinsic {
    fn is_bare(&self) -> bool {
        let Self::Legacy(xt) = self;
        xt.is_bare()
    }
}
impl ExtrinsicCall for UncheckedExtrinsic {
    type Call = RuntimeCall;
    fn call(&self) -> &RuntimeCall {
        let Self::Legacy(xt) = self;
        &xt.0.function
    }
    fn into_call(self) -> RuntimeCall {
        let Self::Legacy(xt) = self;
        xt.0.function
    }
}
impl GetDispatchInfo for UncheckedExtrinsic {
    fn get_dispatch_info(&self) -> DispatchInfo {
        let Self::Legacy(xt) = self;
        let mut info = xt.0.function.get_dispatch_info();
        if let Preamble::Signed(_, _, extension) = &xt.0.preamble {
            info.extension_weight = extension.weight(&xt.0.function);
        }
        info
    }
}
impl ExtrinsicMetadata for UncheckedExtrinsic {
    const VERSIONS: &'static [u8] = &[4, 5];
    type TransactionExtensionPipelines = sp_runtime::traits::ExtensionVariant<
        AccountTxExtension,
        sp_runtime::traits::InvalidVersion,
    >;
}
impl SignedTransactionBuilder for UncheckedExtrinsic {
    type Address = Address;
    type Signature = Signature;
    type Extension = TxExtension;
    fn new_signed_transaction(
        call: RuntimeCall,
        signed: Address,
        signature: Signature,
        ext: TxExtension,
    ) -> Self {
        Self::new_signed(call, signed, signature, ext)
    }
}
impl InherentBuilder for UncheckedExtrinsic {
    fn new_inherent(call: RuntimeCall) -> Self {
        Self::new_bare(call)
    }
}
impl From<UncheckedExtrinsic> for OpaqueExtrinsic {
    #[allow(clippy::expect_used)]
    fn from(xt: UncheckedExtrinsic) -> Self {
        OpaqueExtrinsic::try_from_encoded_extrinsic(&xt.encode())
            .expect("locally encoded extrinsic is length framed")
    }
}
impl serde::Serialize for UncheckedExtrinsic {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.encode())
    }
}

impl<'de> serde::Deserialize<'de> for UncheckedExtrinsic {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bytes = sp_core::bytes::deserialize(deserializer)?;
        let mut input = bytes.as_slice();
        let xt = Self::decode(&mut input).map_err(serde::de::Error::custom)?;
        if !input.is_empty() {
            return Err(serde::de::Error::custom("Trailing extrinsic bytes"));
        }
        Ok(xt)
    }
}

/// Compute the exact SCALE-encoded length of a signed v4 extrinsic without
/// allocating, and enforce the runtime's class-independent `BlockLength`
/// ceiling (`DispatchClass::Mandatory`) before hashing or running signature
/// verification on an oversized extrinsic, without inspecting `get_dispatch_info()`.
fn ensure_within_mandatory_block_length(
    address: &Address,
    signature: &Signature,
    extension: &AccountTxExtension,
    call_len: usize,
) -> Result<(), TransactionValidityError> {
    // Signed v4 body: version byte (0x84) + address + signature + extension + call,
    // prefixed by `Compact<u32>(body_len)` (matches `UncheckedExtrinsic::decode`).
    let body_len = 1usize
        .checked_add(address.encoded_size())
        .and_then(|n| n.checked_add(signature.encoded_size()))
        .and_then(|n| n.checked_add(extension.encoded_size()))
        .and_then(|n| n.checked_add(call_len))
        .ok_or(InvalidTransaction::ExhaustsResources)?;
    let body_len_u32 =
        u32::try_from(body_len).map_err(|_| InvalidTransaction::ExhaustsResources)?;
    let encoded_len = Compact(body_len_u32)
        .encoded_size()
        .checked_add(body_len)
        .ok_or(InvalidTransaction::ExhaustsResources)?;
    let max_len = *<Runtime as frame_system::Config>::BlockLength::get()
        .max
        .get(frame_support::dispatch::DispatchClass::Mandatory) as usize;
    if encoded_len > max_len {
        return Err(InvalidTransaction::ExhaustsResources.into());
    }
    Ok(())
}

pub struct CheckedExtrinsic {
    inner: LegacyChecked,
    // Set only by the PQ signature-checking branch; not present in the wire format.
    pq_signed: pallet_pq_keys::PqAuthorization,
    pq_scheme: Option<pallet_pq_keys::PqScheme>,
    pq_transition: Option<pallet_pq_keys::PreparedPqAuthorization>,
}
impl Checkable<ChainContext> for UncheckedExtrinsic {
    type Checked = CheckedExtrinsic;
    fn check(self, context: &ChainContext) -> Result<Self::Checked, TransactionValidityError> {
        let Self::Legacy(mut xt) = self;
        if let Preamble::Signed(address, signature, extension) = &mut xt.0.preamble {
            if let (
                Address::Id(account),
                Signature::PqMlDsa44 { signer, .. }
                | Signature::PqMlDsa65 { signer, .. }
                | Signature::PqSlhDsaShake128s { signer, .. }
                | Signature::PqMlDsa65Reveal { signer, .. },
            ) = (&*address, &*signature)
            {
                if account != signer || xt.0.function.is_self_contained() {
                    return Err(InvalidTransaction::BadProof.into());
                }
                ensure_within_mandatory_block_length(
                    address,
                    signature,
                    extension,
                    xt.0.function.encoded_size(),
                )?;
                let expected_binding = match signature {
                    Signature::PqMlDsa44 { signer, .. } => crate::PqKeys::has_bound_pq_scheme(
                        signer,
                        pallet_pq_keys::PqScheme::MlDsa44,
                    ),
                    Signature::PqMlDsa65 { signer, .. } => crate::PqKeys::has_bound_pq_scheme(
                        signer,
                        pallet_pq_keys::PqScheme::MlDsa65,
                    ),
                    Signature::PqSlhDsaShake128s { signer, .. } => {
                        crate::PqKeys::has_bound_pq_scheme(
                            signer,
                            pallet_pq_keys::PqScheme::SlhDsaShake128s,
                        )
                    }
                    Signature::PqMlDsa65Reveal { signer, .. } => {
                        crate::PqKeys::has_committed_alg(signer, pallet_pq_keys::KeyAlg::MlDsa65)
                    }
                    _ => false,
                };
                if !expected_binding {
                    return Err(InvalidTransaction::BadProof.into());
                }
                let payload = (
                    subtensor_hashed::MIGRATED_TX_DOMAIN,
                    account,
                    &xt.0.function,
                    &extension.0,
                    extension.0.implicit()?,
                )
                    .encode();
                let mut scheme = None;
                let verified = match signature {
                    Signature::PqMlDsa44 { signer, sig } => {
                        scheme = Some(pallet_pq_keys::PqScheme::MlDsa44);
                        crate::PqKeys::verify_account_signature(
                            signer,
                            pallet_pq_keys::PqScheme::MlDsa44,
                            sig,
                            &payload,
                        )
                    }
                    Signature::PqMlDsa65 { signer, sig } => {
                        scheme = Some(pallet_pq_keys::PqScheme::MlDsa65);
                        crate::PqKeys::verify_account_signature(
                            signer,
                            pallet_pq_keys::PqScheme::MlDsa65,
                            sig,
                            &payload,
                        )
                    }
                    Signature::PqSlhDsaShake128s { signer, sig } => {
                        scheme = Some(pallet_pq_keys::PqScheme::SlhDsaShake128s);
                        crate::PqKeys::verify_account_signature(
                            signer,
                            pallet_pq_keys::PqScheme::SlhDsaShake128s,
                            sig,
                            &payload,
                        )
                    }
                    Signature::PqMlDsa65Reveal {
                        signer,
                        pubkey,
                        sig,
                    } => crate::PqKeys::verify_reveal_signature(signer, pubkey, sig, &payload),
                    _ => false,
                };
                if !verified {
                    return Err(InvalidTransaction::BadProof.into());
                }
                let signer = account.clone();
                return Ok(CheckedExtrinsic {
                    inner: LegacyChecked {
                        signed: fp_self_contained::CheckedSignature::GenericDelegated(
                            ExtrinsicFormat::Signed(signer, extension.clone()),
                        ),
                        function: xt.0.function,
                    },
                    pq_signed: pallet_pq_keys::PqAuthorization::PqKeys,
                    pq_scheme: scheme,
                    pq_transition: match signature {
                        Signature::PqMlDsa65Reveal { signer, pubkey, .. } => {
                            Some(pallet_pq_keys::PreparedPqAuthorization::Reveal {
                                account: signer.clone(),
                                public: pubkey.clone(),
                            })
                        }
                        _ => None,
                    },
                });
            }
            if let Signature::P384Rolling { pubkey, sig, next } = &*signature {
                if pallet_pq_keys::EcFrozen::<Runtime>::get()
                    && !<crate::proxy_filters::FrozenEcAllowedCalls as frame_support::traits::Contains<
                        RuntimeCall,
                    >>::contains(&xt.0.function)
                {
                    return Err(InvalidTransaction::Call.into());
                }
                if let Address::Id(account) = &*address {
                    if xt.0.function.is_self_contained() || next.is_zero() {
                        return Err(InvalidTransaction::BadProof.into());
                    }
                    ensure_within_mandatory_block_length(
                        address,
                        signature,
                        extension,
                        xt.0.function.encoded_size(),
                    )?;
                    let next_commitment = pallet_pq_keys::KeyCommitment {
                        alg: pallet_pq_keys::KeyAlg::P384Rolling,
                        hash: *next,
                    };
                    let Some(current) = pallet_pq_keys::PqCommitmentOf::<Runtime>::get(account)
                    else {
                        return Err(InvalidTransaction::BadProof.into());
                    };
                    if current.alg != pallet_pq_keys::KeyAlg::P384Rolling
                        || current.hash.is_zero()
                        || current == next_commitment
                    {
                        return Err(InvalidTransaction::BadProof.into());
                    }
                    let payload = (
                        subtensor_hashed::MIGRATED_TX_DOMAIN,
                        account,
                        &xt.0.function,
                        &extension.0,
                        extension.0.implicit()?,
                    )
                        .encode();
                    if !crate::PqKeys::verify_p384_signature(account, pubkey, sig, &payload, *next)
                    {
                        return Err(InvalidTransaction::BadProof.into());
                    }
                    return Ok(CheckedExtrinsic {
                        inner: LegacyChecked {
                            signed: fp_self_contained::CheckedSignature::GenericDelegated(
                                ExtrinsicFormat::Signed(account.clone(), extension.clone()),
                            ),
                            function: xt.0.function,
                        },
                        pq_signed: pallet_pq_keys::PqAuthorization::P384Rolling,
                        pq_scheme: None,
                        pq_transition: Some(pallet_pq_keys::PreparedPqAuthorization::Roll {
                            account: account.clone(),
                            next: next_commitment,
                        }),
                    });
                }
                return Err(InvalidTransaction::BadProof.into());
            }
            if let Signature::P384RollingTransition {
                pubkey,
                sig,
                next_alg,
                next_hash,
            } = &*signature
            {
                if pallet_pq_keys::EcFrozen::<Runtime>::get()
                    && !<crate::proxy_filters::FrozenEcAllowedCalls as frame_support::traits::Contains<
                        RuntimeCall,
                    >>::contains(&xt.0.function)
                {
                    return Err(InvalidTransaction::Call.into());
                }
                if let Address::Id(account) = &*address {
                    if xt.0.function.is_self_contained() {
                        return Err(InvalidTransaction::BadProof.into());
                    }
                    ensure_within_mandatory_block_length(
                        address,
                        signature,
                        extension,
                        xt.0.function.encoded_size(),
                    )?;
                    let Some(alg) = pallet_pq_keys::KeyAlg::from_byte(*next_alg) else {
                        return Err(InvalidTransaction::BadProof.into());
                    };
                    let next_commitment = pallet_pq_keys::KeyCommitment {
                        alg,
                        hash: *next_hash,
                    };
                    if !pallet_pq_keys::supported_commitment(&next_commitment) {
                        return Err(InvalidTransaction::BadProof.into());
                    }
                    let Some(current) = pallet_pq_keys::PqCommitmentOf::<Runtime>::get(account)
                    else {
                        return Err(InvalidTransaction::BadProof.into());
                    };
                    if current.alg != pallet_pq_keys::KeyAlg::P384Rolling
                        || current.hash.is_zero()
                        || current == next_commitment
                    {
                        return Err(InvalidTransaction::BadProof.into());
                    }
                    let payload = (
                        subtensor_hashed::MIGRATED_TX_DOMAIN,
                        account,
                        &xt.0.function,
                        &extension.0,
                        extension.0.implicit()?,
                    )
                        .encode();
                    if !crate::PqKeys::verify_p384_transition_signature(
                        account,
                        pubkey,
                        sig,
                        &payload,
                        next_commitment,
                    ) {
                        return Err(InvalidTransaction::BadProof.into());
                    }
                    return Ok(CheckedExtrinsic {
                        inner: LegacyChecked {
                            signed: fp_self_contained::CheckedSignature::GenericDelegated(
                                ExtrinsicFormat::Signed(account.clone(), extension.clone()),
                            ),
                            function: xt.0.function,
                        },
                        pq_signed: pallet_pq_keys::PqAuthorization::P384Rolling,
                        pq_scheme: None,
                        pq_transition: Some(pallet_pq_keys::PreparedPqAuthorization::Roll {
                            account: account.clone(),
                            next: next_commitment,
                        }),
                    });
                }
                return Err(InvalidTransaction::BadProof.into());
            }
            if matches!(
                signature,
                Signature::PqMlDsa44 { .. }
                    | Signature::PqMlDsa65 { .. }
                    | Signature::PqSlhDsaShake128s { .. }
                    | Signature::PqMlDsa65Reveal { .. }
                    | Signature::P384RollingTransition { .. }
            ) {
                return Err(InvalidTransaction::BadProof.into());
            }
            // Context is derived only from the signed address, never caller-supplied state.
            extension.1 = None;
            extension.2 = None;
            if let Address::Raw(bytes) = &*address {
                if xt.0.function.is_self_contained() {
                    return Err(InvalidTransaction::Call.into());
                }
                let authorization = AccountAuthorization::from_bytes(bytes)
                    .map_err(|_| InvalidTransaction::BadProof)?;
                let account = authorization.account();
                let mut pq_authorization = pallet_pq_keys::PqAuthorization::HashedPq;
                let call_len = xt.0.function.encoded_size();
                ensure_within_mandatory_block_length(address, signature, extension, call_len)?;
                let len =
                    u32::try_from(call_len).map_err(|_| InvalidTransaction::ExhaustsResources)?;
                let max_block = <Runtime as frame_system::Config>::BlockWeights::get().max_block;
                let pq_outer_kind = authorization.pq_outer_signer_kind();
                let sudo_mode = crate::hashed_auth::classify_sudo_call_with_signer_kind(
                    &account,
                    &xt.0.function,
                    pq_outer_kind,
                );
                let full_sudo = sudo_mode.is_full();
                let mut validated_stateless = None;
                match &authorization {
                    AccountAuthorization::V1(address) => {
                        if crate::PqKeys::is_bound(&account) {
                            return Err(InvalidTransaction::BadSigner.into());
                        }
                        let matches = matches!(
                            (&*signature, address.scheme),
                            (Signature::Sr25519(_), subtensor_hashed::Scheme::Sr25519)
                                | (Signature::Ed25519(_), subtensor_hashed::Scheme::Ed25519)
                        );
                        if !matches
                            || (address.scheme == subtensor_hashed::Scheme::Ed25519
                                && is_small_order_ed25519_encoding(&address.public_key))
                        {
                            return Err(InvalidTransaction::BadProof.into());
                        }
                        let auth_weight = crate::hashed_auth::v1_authorization_weight(
                            address.scheme,
                            address.generation,
                            len,
                        );
                        if auth_weight.any_gt(max_block) {
                            return Err(InvalidTransaction::ExhaustsResources.into());
                        }
                        let is_unregistered = !crate::HashedAccounts::is_registered(&account);
                        let pause_exception =
                            !is_unregistered && crate::hashed_auth::v1_pause_exception(&account);
                        pq_authorization = if !pause_exception {
                            pallet_pq_keys::PqAuthorization::Classical
                        } else {
                            pallet_pq_keys::PqAuthorization::HashedRotating
                        };
                        if is_unregistered {
                            if !full_sudo
                                && !<Runtime as pallet_hashed_accounts::Config>::Enabled::get()
                            {
                                return Err(InvalidTransaction::BadProof.into());
                            }
                            if address.generation != 0 {
                                return Err(InvalidTransaction::BadProof.into());
                            }
                            let candidate_descriptor = subtensor_hashed::Descriptor {
                                version: subtensor_hashed::VERSION,
                                scheme: address.scheme,
                                initial_commitment: subtensor_hashed::key_commitment(
                                    address.scheme,
                                    &address.public_key,
                                ),
                            };
                            if subtensor_hashed::account_id(&candidate_descriptor)
                                != *AsRef::<[u8; 32]>::as_ref(&account)
                            {
                                return Err(InvalidTransaction::BadProof.into());
                            }
                            if !signature.verify(
                                signing_hash(address, &xt.0.function, &extension.0)?.as_slice(),
                                &AccountId::new(address.public_key),
                            ) {
                                return Err(InvalidTransaction::BadProof.into());
                            }
                        }
                        // The pause exception requires an existing commitment and valid signature.
                        let v1_mode = if pause_exception
                            && sudo_mode == pallet_hashed_accounts::SudoOverrideMode::None
                        {
                            pallet_hashed_accounts::SudoOverrideMode::DisabledPauseOnly
                        } else {
                            sudo_mode
                        };
                        crate::HashedAccounts::check_authorization_with_mode(
                            &account,
                            address.scheme,
                            &address.public_key,
                            address.generation,
                            address.next_commitment,
                            v1_mode,
                        )
                        .map_err(|_| InvalidTransaction::BadProof)?;
                        if !is_unregistered
                            && !signature.verify(
                                signing_hash(address, &xt.0.function, &extension.0)?.as_slice(),
                                &AccountId::new(address.public_key),
                            )
                        {
                            return Err(InvalidTransaction::BadProof.into());
                        }
                    }
                    AccountAuthorization::Falcon(header) => {
                        if crate::PqKeys::is_bound(&account) {
                            return Err(InvalidTransaction::BadSigner.into());
                        }
                        if !matches!(signature, Signature::Ed25519(marker)
                            if marker.0 == subtensor_hashed::mldsa::CARRIER_SIGNATURE)
                        {
                            return Err(InvalidTransaction::BadProof.into());
                        }
                        let is_fixed = subtensor_hashed::falcon::is_fixed_profile(header.algorithm);
                        let is_unregistered_rotating =
                            !is_fixed && !crate::HashedAccounts::is_registered_mldsa(&account);
                        let enabled_allowed = if is_unregistered_rotating {
                            full_sudo
                        } else {
                            sudo_mode.allows_disabled_pause()
                        };
                        if !enabled_allowed
                            && !<Runtime as pallet_hashed_accounts::Config>::Enabled::get()
                        {
                            return Err(InvalidTransaction::BadProof.into());
                        }
                        let auth_weight = crate::hashed_auth::falcon_authorization_weight(
                            header.algorithm,
                            header.generation,
                            len,
                        );
                        if auth_weight.any_gt(max_block) {
                            return Err(InvalidTransaction::ExhaustsResources.into());
                        }
                        if (is_fixed || is_unregistered_rotating) && header.generation != 0 {
                            return Err(InvalidTransaction::BadProof.into());
                        }
                        let ticket = crate::HashedAccounts::check_mldsa_authorization_pre_verify(
                            &account,
                            header.algorithm,
                            &header.public_key,
                            header.generation,
                            header.next_commitment,
                            sudo_mode,
                        )
                        .map_err(|_| InvalidTransaction::BadProof)?;
                        let address = subtensor_hashed::falcon::SignerAddress::from_bytes(bytes)
                            .map_err(|_| InvalidTransaction::BadProof)?;
                        let payload = (&xt.0.function, &extension.0, extension.0.implicit()?);
                        if !address.verify_signature_encoded(&payload) {
                            return Err(InvalidTransaction::BadProof.into());
                        }
                        crate::HashedAccounts::check_mldsa_auto_register_ready(&ticket)
                            .map_err(|_| InvalidTransaction::BadProof)?;
                        if is_fixed {
                            validated_stateless = Some(ticket);
                        }
                    }
                    AccountAuthorization::MlDsa(header) => {
                        if crate::PqKeys::is_bound(&account) {
                            return Err(InvalidTransaction::BadSigner.into());
                        }
                        if !matches!(signature, Signature::Ed25519(marker)
                            if marker.0 == subtensor_hashed::mldsa::CARRIER_SIGNATURE)
                        {
                            return Err(InvalidTransaction::BadProof.into());
                        }
                        let is_fixed = header.algorithm == subtensor_hashed::mldsa::FIXED_ALGORITHM;
                        let is_unregistered_rotating =
                            !is_fixed && !crate::HashedAccounts::is_registered_mldsa(&account);
                        let enabled_allowed = if is_unregistered_rotating {
                            full_sudo
                        } else {
                            sudo_mode.allows_disabled_pause()
                        };
                        if !enabled_allowed
                            && !<Runtime as pallet_hashed_accounts::Config>::Enabled::get()
                        {
                            return Err(InvalidTransaction::BadProof.into());
                        }
                        let auth_weight = crate::hashed_auth::mldsa_authorization_weight(
                            header.algorithm,
                            header.generation,
                            len,
                        );
                        if auth_weight.any_gt(max_block) {
                            return Err(InvalidTransaction::ExhaustsResources.into());
                        }
                        if (is_fixed || is_unregistered_rotating) && header.generation != 0 {
                            return Err(InvalidTransaction::BadProof.into());
                        }
                        let ticket = crate::HashedAccounts::check_mldsa_authorization_pre_verify(
                            &account,
                            header.algorithm,
                            &header.public_key,
                            header.generation,
                            header.next_commitment,
                            sudo_mode,
                        )
                        .map_err(|_| InvalidTransaction::BadProof)?;
                        let address = subtensor_hashed::mldsa::SignerAddress::from_bytes(bytes)
                            .map_err(|_| InvalidTransaction::BadProof)?;
                        let payload = (&xt.0.function, &extension.0, extension.0.implicit()?);
                        if !address.verify_signature_encoded(&payload) {
                            return Err(InvalidTransaction::BadProof.into());
                        }
                        crate::HashedAccounts::check_mldsa_auto_register_ready(&ticket)
                            .map_err(|_| InvalidTransaction::BadProof)?;
                        if is_fixed {
                            validated_stateless = Some(ticket);
                        }
                    }
                }
                extension.1 = Some(authorization);
                extension.2 = validated_stateless;
                return Ok(CheckedExtrinsic {
                    inner: LegacyChecked {
                        signed: fp_self_contained::CheckedSignature::GenericDelegated(
                            ExtrinsicFormat::Signed(account, extension.clone()),
                        ),
                        function: xt.0.function,
                    },
                    pq_signed: pq_authorization,
                    pq_scheme: None,
                    pq_transition: None,
                });
            }
        }
        Ok(CheckedExtrinsic {
            inner: xt.check(context)?,
            pq_signed: pallet_pq_keys::PqAuthorization::Classical,
            pq_scheme: None,
            pq_transition: None,
        })
    }
    #[cfg(feature = "try-runtime")]
    fn unchecked_into_checked_i_know_what_i_am_doing(
        self,
        context: &ChainContext,
    ) -> Result<Self::Checked, TransactionValidityError> {
        let Self::Legacy(xt) = &self;
        if matches!(
            &xt.0.preamble,
            Preamble::Signed(Address::Raw(_), _, _)
                | Preamble::Signed(_, Signature::PqMlDsa44 { .. }, _)
                | Preamble::Signed(_, Signature::PqMlDsa65 { .. }, _)
                | Preamble::Signed(_, Signature::PqSlhDsaShake128s { .. }, _)
                | Preamble::Signed(_, Signature::PqMlDsa65Reveal { .. }, _)
                | Preamble::Signed(_, Signature::P384Rolling { .. }, _)
                | Preamble::Signed(_, Signature::P384RollingTransition { .. }, _)
        ) {
            return self.check(context);
        }
        let Self::Legacy(xt) = self;
        Ok(CheckedExtrinsic {
            inner: xt.unchecked_into_checked_i_know_what_i_am_doing(context)?,
            pq_signed: pallet_pq_keys::PqAuthorization::Classical,
            pq_scheme: None,
            pq_transition: None,
        })
    }
}
impl GetDispatchInfo for CheckedExtrinsic {
    fn get_dispatch_info(&self) -> DispatchInfo {
        let mut info = self.inner.function.get_dispatch_info();
        if let fp_self_contained::CheckedSignature::GenericDelegated(ExtrinsicFormat::Signed(
            _,
            extension,
        )) = &self.inner.signed
        {
            info.extension_weight = extension.weight(&self.inner.function);
            if matches!(
                self.pq_signed,
                pallet_pq_keys::PqAuthorization::PqKeys
                    | pallet_pq_keys::PqAuthorization::P384Rolling
            ) {
                if matches!(
                    self.pq_transition,
                    Some(pallet_pq_keys::PreparedPqAuthorization::Roll { .. })
                ) {
                    info.extension_weight = info.extension_weight.saturating_add(
                        <Runtime as pallet_pq_keys::Config>::WeightInfo::p384_signature_verify(),
                    );
                    return info;
                }
                if matches!(
                    self.pq_transition,
                    Some(pallet_pq_keys::PreparedPqAuthorization::Reveal { .. })
                ) {
                    info.extension_weight = info.extension_weight.saturating_add(
                        <Runtime as pallet_pq_keys::Config>::WeightInfo::reveal_ml_dsa_commitment(),
                    );
                }
                let len = u32::try_from(self.inner.function.encoded_size()).unwrap_or(u32::MAX);
                let verify_weight = match self.pq_scheme {
                    Some(pallet_pq_keys::PqScheme::MlDsa44) => <Runtime as pallet_pq_keys::Config>::WeightInfo::ml_dsa_44_signature_verify(len),
                    Some(pallet_pq_keys::PqScheme::MlDsa65) => <Runtime as pallet_pq_keys::Config>::WeightInfo::pq_signature_verify(len),
                    Some(pallet_pq_keys::PqScheme::SlhDsaShake128s) => <Runtime as pallet_pq_keys::Config>::WeightInfo::slh_dsa_shake_128s_signature_verify(len),
                    None => Weight::zero(),
                };
                info.extension_weight = info.extension_weight.saturating_add(verify_weight);
            }
        }
        info
    }
}
impl CheckedExtrinsic {
    fn signer_contexts(
        &self,
    ) -> (
        Option<AccountId>,
        Option<(AccountId, crate::hashed_auth::PqOuterSignerKind)>,
    ) {
        match &self.inner.signed {
            fp_self_contained::CheckedSignature::GenericDelegated(ExtrinsicFormat::Signed(
                account,
                extension,
            )) => {
                let stateless = extension
                    .1
                    .as_ref()
                    .is_some_and(AccountAuthorization::is_off_curve_stateless_fixed)
                    .then(|| account.clone());
                let pq_outer = extension
                    .1
                    .as_ref()
                    .map(AccountAuthorization::pq_outer_signer_kind)
                    .filter(|k| k.can_act_as_pq_parent())
                    .map(|k| (account.clone(), k));
                (stateless, pq_outer)
            }
            _ => (None, None),
        }
    }
}

#[allow(deprecated)]
impl Applyable for CheckedExtrinsic {
    type Call = RuntimeCall;
    fn validate<U: ValidateUnsigned<Call = RuntimeCall>>(
        &self,
        source: TransactionSource,
        info: &DispatchInfoOf<RuntimeCall>,
        len: usize,
    ) -> TransactionValidity {
        let signer = match &self.inner.signed {
            fp_self_contained::CheckedSignature::GenericDelegated(ExtrinsicFormat::Signed(
                signer,
                _,
            )) => Some(signer.clone()),
            _ => None,
        };
        let (stateless_signer, pq_outer_signer) = self.signer_contexts();
        crate::hashed_auth::with_stateless_pq_signer(stateless_signer, || {
            crate::hashed_auth::with_pq_outer_signer(pq_outer_signer, || {
                pallet_pq_keys::with_pq_authorization_for(self.pq_signed, signer, || {
                    self.inner.validate::<U>(source, info, len).map(|valid| {
                        if let Some(pallet_pq_keys::PreparedPqAuthorization::Roll {
                            account,
                            next,
                        }) = &self.pq_transition
                        {
                            let (current_tag, _) =
                                crate::PqKeys::rolling_transaction_tags(account, next.hash);
                            // Emit the current commitment tag being consumed so at most one
                            // rolling transaction per commitment can sit in the pool.
                            sp_runtime::transaction_validity::ValidTransaction::with_tag_prefix(
                                "PqKeys:P384Rolling",
                            )
                            .combine_with(valid)
                            .and_provides(current_tag)
                            .into()
                        } else {
                            valid
                        }
                    })
                })
            })
        })
    }
    fn apply<U: ValidateUnsigned<Call = RuntimeCall>>(
        self,
        info: &DispatchInfoOf<RuntimeCall>,
        len: usize,
    ) -> sp_runtime::ApplyExtrinsicResultWithInfo<PostDispatchInfoOf<RuntimeCall>> {
        let (stateless_signer, pq_outer_signer) = self.signer_contexts();
        crate::hashed_auth::with_stateless_pq_signer(stateless_signer, || {
            crate::hashed_auth::with_pq_outer_signer(pq_outer_signer, || {
                let full_sudo = match &self.inner.signed {
                    fp_self_contained::CheckedSignature::GenericDelegated(
                        ExtrinsicFormat::Signed(account, _),
                    ) => crate::hashed_auth::is_active_sudo_call(account, &self.inner.function),
                    _ => false,
                };
                crate::hashed_auth::with_full_sudo_override(full_sudo, || {
                    crate::hashed_auth::with_registration_extrinsic_length(len, || {
                        let pq_signed = self.pq_signed;
                        let signer = match &self.inner.signed {
                            fp_self_contained::CheckedSignature::GenericDelegated(
                                ExtrinsicFormat::Signed(signer, _),
                            ) => Some(signer.clone()),
                            _ => None,
                        };
                        let authorized = matches!(&self.inner.signed,
                            fp_self_contained::CheckedSignature::GenericDelegated(ExtrinsicFormat::Signed(_, extension)) if extension.1.is_some());
                        if !authorized && !pq_signed.is_pq() && self.pq_transition.is_none() {
                            return self.inner.apply::<U>(info, len);
                        }
                        let pq_transition = self.pq_transition;
                        let inner = self.inner;
                        frame_support::storage::transactional::with_transaction_opaque_err(|| -> frame_support::storage::TransactionOutcome<sp_runtime::ApplyExtrinsicResultWithInfo<PostDispatchInfoOf<RuntimeCall>>> {
                            // Keep permanently PQ-bound accounts sufficient so balance draining
                            // cannot reap the account and reset its nonce (#34).
                            if matches!(
                                pq_signed,
                                pallet_pq_keys::PqAuthorization::PqKeys
                                    | pallet_pq_keys::PqAuthorization::P384Rolling
                            )
                                && let Some(ref who) = signer
                                && frame_system::Account::<Runtime>::get(who).sufficients == 0
                            {
                                frame_system::Pallet::<Runtime>::inc_sufficients(who);
                            }
                            // Run the authenticated key transition inside the outer validity
                            // transaction so validity errors (nonce/payment/weight) roll back,
                            // while Ok(Err(DispatchError)) still commits the transition (#51).
                            if let Some(ref transition) = pq_transition {
                                let transition_result = match transition {
                                    pallet_pq_keys::PreparedPqAuthorization::Roll { account, next } => {
                                        crate::PqKeys::commit_p384_rotation(account, *next)
                                    }
                                    pallet_pq_keys::PreparedPqAuthorization::Reveal { account, public } => {
                                        crate::PqKeys::reveal_committed_ml_dsa(account, public.clone())
                                    }
                                };
                                if transition_result.is_err() {
                                    return frame_support::storage::TransactionOutcome::Rollback(Err(
                                        InvalidTransaction::Stale.into(),
                                    ));
                                }
                            }
                            let result = pallet_pq_keys::with_pq_authorization_for(pq_signed, signer, || {
                                inner.apply::<U>(info, len)
                            });
                            if result.is_ok() {
                                frame_support::storage::TransactionOutcome::Commit(result)
                            } else {
                                frame_support::storage::TransactionOutcome::Rollback(result)
                            }
                        })
                        .map_err(|_| InvalidTransaction::ExhaustsResources)?
                    })
                })
            })
        })
    }
    fn call(&self) -> &RuntimeCall {
        &self.inner.function
    }
}

/// Unwrap a single-level `Utility::batch_all([HashedAccounts::check_registration_deposit, inner])`
/// wrapper used to cap first-spend off-curve auto-registration deposits without breaking top-level
/// call rules (`MevShield::submit_encrypted` validation and `Proxy::proxy` `RealPaysFee` for
/// `Pays::Yes` calls; `Pays::No` calls stay billed to the signer).
pub(crate) fn unwrap_deposit_guarded_call(call: &RuntimeCall) -> &RuntimeCall {
    if let RuntimeCall::Utility(crate::pallet_utility::Call::batch_all { calls }) = call
        && let [
            RuntimeCall::HashedAccounts(pallet_hashed_accounts::Call::check_registration_deposit {
                ..
            }),
            inner,
        ] = calls.as_slice()
    {
        return inner;
    }
    call
}

/// Syntactic proposer recognition, not authorization. The API's extrinsic
/// decoder already enforces memory and call-depth bounds. Inspect only the
/// signed outer call, without repeating expensive signature verification.
/// The proposer applies the outer extrinsic through Executive before decrypting
/// or applying its inner transaction; both still require normal authorization.
pub(crate) fn shielded_transaction(
    xt: UncheckedExtrinsic,
) -> Option<stp_shield::ShieldedTransaction> {
    let UncheckedExtrinsic::Legacy(xt) = xt;
    if !matches!(xt.0.preamble, Preamble::Signed(..)) {
        return None;
    }
    stp_shield::ShieldedTransaction::parse(crate::MevShield::carrier_ciphertext_in(
        unwrap_deposit_guarded_call(&xt.0.function),
    )?)
}

/// Proposer gate, read on the in-block state right after `xt` was applied with a
/// successful dispatch outcome: whether the carrier it recognized via
/// [`shielded_transaction`] actually ran. A deposit guard is `batch_all`, which fails
/// as a whole when any call in it fails, so a successful outcome reached the carrier's
/// wrapper; the locator then checks the wrapper did not swallow the carrier's failure.
pub(crate) fn carrier_dispatched(xt: UncheckedExtrinsic) -> bool {
    let UncheckedExtrinsic::Legacy(xt) = xt;
    matches!(xt.0.preamble, Preamble::Signed(..))
        && crate::MevShield::carrier_dispatched_in(unwrap_deposit_guarded_call(&xt.0.function))
}

/// Only signed or self-contained user transactions within `pallet_shield::MAX_EXTRINSIC_DEPTH`
/// may be unshielded into a block (`UncheckedExtrinsic::decode` itself allows up to
/// `frame_support::MAX_EXTRINSIC_DEPTH = 256`).
pub(crate) fn is_unshieldable_tx(xt: &UncheckedExtrinsic) -> bool {
    let UncheckedExtrinsic::Legacy(xt) = xt;
    if !(matches!(xt.0.preamble, Preamble::Signed(..)) || xt.0.function.is_self_contained()) {
        return false;
    }
    let encoded = xt.0.function.encode();
    RuntimeCall::decode_all_with_depth_limit(
        pallet_shield::MAX_EXTRINSIC_DEPTH,
        &mut encoded.as_slice(),
    )
    .is_ok()
}
