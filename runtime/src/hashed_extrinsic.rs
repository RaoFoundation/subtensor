//! Standard signed-v4 framing for both ordinary and rotating accounts.
//! No call is intercepted or rewritten while decoding.
use crate::{
    AccountId, Address, ChainContext, Runtime, RuntimeCall, Signature, TxExtension,
    hashed_auth::{AccountAuthorization, AccountTxExtension},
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
use scale_info::{Type, TypeInfo};
use sp_core::H160;
use sp_runtime::{
    OpaqueExtrinsic,
    generic::{self, ExtrinsicFormat, Preamble},
    traits::{
        Applyable, Checkable, DispatchInfoOf, ExtrinsicCall, ExtrinsicLike, ExtrinsicMetadata,
        PostDispatchInfoOf, TransactionExtension, ValidateUnsigned, Verify,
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
pub(crate) fn signing_hash(
    address: &SignerAddress,
    call: &RuntimeCall,
    extension: &TxExtension,
) -> Result<[u8; 32], TransactionValidityError> {
    let payload = (call, extension, extension.implicit()?);
    address
        .signing_hash_encoded(&payload)
        .ok_or_else(|| InvalidTransaction::ExhaustsResources.into())
}

impl Decode for UncheckedExtrinsic {
    fn decode<I: Input>(input: &mut I) -> Result<Self, codec::Error> {
        let expected: Compact<u32> = Decode::decode(input)?;
        let mut input = CountedInput::new(input);
        let preamble = match input.read_byte()? {
            0x84 => {
                let address = decode_address(&mut input)?;
                let signature = Signature::decode(&mut input)?;
                let mut extension = AccountTxExtension::decode(&mut input)?;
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
                Preamble::General(0, AccountTxExtension::decode(&mut input)?)
            }
            _ => return Err("Invalid extrinsic format".into()),
        };
        let function = decode_call(&mut input)?;
        if input.count() != u64::from(expected.0) {
            return Err("Invalid extrinsic length prefix".into());
        }
        Ok(Self::Legacy(
            generic::UncheckedExtrinsic { preamble, function }.into(),
        ))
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
    type TransactionExtensions = AccountTxExtension;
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
        OpaqueExtrinsic::from_bytes(&xt.encode())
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

pub struct CheckedExtrinsic(LegacyChecked);
impl Checkable<ChainContext> for UncheckedExtrinsic {
    type Checked = CheckedExtrinsic;
    fn check(self, context: &ChainContext) -> Result<Self::Checked, TransactionValidityError> {
        let Self::Legacy(mut xt) = self;
        if let Preamble::Signed(address, signature, extension) = &mut xt.0.preamble {
            // Context is derived only from the signed address, never caller-supplied state.
            extension.1 = None;
            extension.2 = None;
            if let Address::Raw(ref bytes) = *address {
                if xt.0.function.is_self_contained() {
                    return Err(InvalidTransaction::Call.into());
                }
                let authorization = AccountAuthorization::from_bytes(bytes)
                    .map_err(|_| InvalidTransaction::BadProof)?;
                let account = authorization.account();
                let call_len = xt.0.function.encoded_size();
                let len =
                    u32::try_from(call_len).map_err(|_| InvalidTransaction::ExhaustsResources)?;
                ensure_within_mandatory_block_length(address, signature, extension, call_len)?;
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
                        let matches = matches!(
                            (&*signature, address.scheme),
                            (Signature::Sr25519(_), subtensor_hashed::Scheme::Sr25519)
                                | (Signature::Ed25519(_), subtensor_hashed::Scheme::Ed25519)
                        );
                        if !matches {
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
                        if is_unregistered {
                            if !full_sudo
                                && !<Runtime as pallet_hashed_accounts::Config>::Enabled::get()
                            {
                                return Err(InvalidTransaction::BadProof.into());
                            }
                            if address.generation != 0 {
                                return Err(InvalidTransaction::BadProof.into());
                            }
                            // Bind the claimed generation-0 public key to `account` first
                            // (pure Blake2b, zero DB reads) so mutated accounts/keys fail with
                            // `BadProof` before reading balances or running `can_auto_register`.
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
                            // Verify the cheap classical signature BEFORE `can_auto_register`
                            // runs the all-subnet alias availability check.
                            if !signature.verify(
                                signing_hash(address, &xt.0.function, &extension.0)?.as_slice(),
                                &AccountId::new(address.public_key),
                            ) {
                                return Err(InvalidTransaction::BadProof.into());
                            }
                        }
                        crate::HashedAccounts::check_authorization_with_mode(
                            &account,
                            address.scheme,
                            &address.public_key,
                            address.generation,
                            address.next_commitment,
                            sudo_mode,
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
                        // Fail before matrix expansion when the protocol is disabled,
                        // state is stale, or calibrated verification cannot fit a block.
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
                return Ok(CheckedExtrinsic(LegacyChecked {
                    signed: fp_self_contained::CheckedSignature::GenericDelegated(
                        ExtrinsicFormat::Signed(account, extension.clone()),
                    ),
                    function: xt.0.function,
                }));
            }
        }
        Ok(CheckedExtrinsic(xt.check(context)?))
    }
    #[cfg(feature = "try-runtime")]
    fn unchecked_into_checked_i_know_what_i_am_doing(
        self,
        context: &ChainContext,
    ) -> Result<Self::Checked, TransactionValidityError> {
        let Self::Legacy(xt) = &self;
        if matches!(&xt.0.preamble, Preamble::Signed(Address::Raw(_), _, _)) {
            return self.check(context);
        }
        let Self::Legacy(xt) = self;
        Ok(CheckedExtrinsic(
            xt.unchecked_into_checked_i_know_what_i_am_doing(context)?,
        ))
    }
}
impl GetDispatchInfo for CheckedExtrinsic {
    fn get_dispatch_info(&self) -> DispatchInfo {
        let mut info = self.0.function.get_dispatch_info();
        if let fp_self_contained::CheckedSignature::GenericDelegated(ExtrinsicFormat::Signed(
            _,
            extension,
        )) = &self.0.signed
        {
            info.extension_weight = extension.weight(&self.0.function);
        }
        info
    }
}
impl UncheckedExtrinsic {
    /// True iff this signed extrinsic qualifies for zero-fee Sudo/Shield-carrier exemption
    /// (zero tip + active Sudo/wrapper/Shield-carrier signer), matching
    /// `ChargeTransactionPaymentWrapper::validate` so signed fee RPC quotes agree with charging.
    pub(crate) fn is_sudo_fee_exempt_quote(&self) -> bool {
        use sp_runtime::traits::Zero as _;
        let Self::Legacy(xt) = self;
        let Preamble::Signed(address, _sig, extension) = &xt.0.preamble else {
            return false;
        };
        let tip = ((extension.0).1).0.tip();
        if !tip.is_zero() {
            return false;
        }
        let (account, pq_kind) = if let Some(auth) = &extension.1 {
            (auth.account(), auth.pq_outer_signer_kind())
        } else if let Address::Id(who) = address {
            (who.clone(), crate::hashed_auth::PqOuterSignerKind::None)
        } else {
            return false;
        };
        crate::hashed_auth::classify_sudo_call_with_signer_kind(&account, &xt.0.function, pq_kind)
            .is_full()
    }
}

impl CheckedExtrinsic {
    fn signer_contexts(
        &self,
    ) -> (
        Option<AccountId>,
        Option<(AccountId, crate::hashed_auth::PqOuterSignerKind)>,
    ) {
        match &self.0.signed {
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

impl Applyable for CheckedExtrinsic {
    type Call = RuntimeCall;
    fn validate<U: ValidateUnsigned<Call = RuntimeCall>>(
        &self,
        source: TransactionSource,
        info: &DispatchInfoOf<RuntimeCall>,
        len: usize,
    ) -> TransactionValidity {
        let (stateless_signer, pq_outer_signer) = self.signer_contexts();
        crate::hashed_auth::with_stateless_pq_signer(stateless_signer, || {
            crate::hashed_auth::with_pq_outer_signer(pq_outer_signer, || {
                self.0.validate::<U>(source, info, len)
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
                let full_sudo = match &self.0.signed {
                    fp_self_contained::CheckedSignature::GenericDelegated(
                        ExtrinsicFormat::Signed(account, _),
                    ) => crate::hashed_auth::is_active_sudo_call(account, &self.0.function),
                    _ => false,
                };
                crate::hashed_auth::with_full_sudo_override(full_sudo, || {
                    crate::hashed_auth::with_registration_extrinsic_length(len, || {
                        let authorized = matches!(&self.0.signed,
                            fp_self_contained::CheckedSignature::GenericDelegated(ExtrinsicFormat::Signed(_, extension)) if extension.1.is_some());
                        if !authorized {
                            return self.0.apply::<U>(info, len);
                        }
                        frame_support::storage::transactional::with_transaction_opaque_err(|| {
                            let result = self.0.apply::<U>(info, len);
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
        &self.0.function
    }
}

/// Unwrap a single-level `Utility::batch_all([HashedAccounts::check_registration_deposit, inner])`
/// wrapper used to cap first-spend off-curve auto-registration deposits without breaking top-level
/// call rules (`MevShield::submit_encrypted`, `ColdkeyPaysFeeCalls`, `Proxy::proxy` `RealPaysFee`).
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
    let RuntimeCall::MevShield(call) = unwrap_deposit_guarded_call(&xt.0.function) else {
        return None;
    };
    stp_shield::ShieldedTransaction::parse(crate::MevShield::carrier_ciphertext(call)?)
}
