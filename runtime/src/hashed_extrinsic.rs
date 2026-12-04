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
/// allocating, and enforce the runtime's per-class block length ceiling before
/// hashing or running post-quantum verification on an oversized extrinsic.
fn ensure_within_block_length(
    address: &Address,
    signature: &Signature,
    extension: &AccountTxExtension,
    call_len: usize,
    info: &DispatchInfo,
) -> Result<u32, TransactionValidityError> {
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
        .get(info.class) as usize;
    if encoded_len > max_len {
        return Err(InvalidTransaction::ExhaustsResources.into());
    }
    u32::try_from(encoded_len).map_err(|_| InvalidTransaction::ExhaustsResources.into())
}

/// Cheap state-backed pre-admission for registrationless fixed-key PQ signers
/// and generation-0 auto-registering off-curve rotating signers (both v1
/// classical rotating and v2 ML-DSA/Falcon rotating).
/// Rejects unfunded, stale, and unbacked fee-free spam — including accounts
/// unable to cover `exact_fee + registration_deposit` — before running pure-Wasm
/// curve decompression (`rejects_legacy_public_keys`), subnet alias scans
/// (`can_auto_register`), or ML-DSA/Falcon verification.
#[allow(clippy::too_many_arguments)]
fn pre_admit_stateless_pq(
    account: &AccountId,
    call: &RuntimeCall,
    extension: &TxExtension,
    info: &DispatchInfo,
    encoded_len: u32,
    auth_weight: frame_support::weights::Weight,
    extra_reserve: crate::TaoBalance,
    sudo_override: bool,
) -> Result<(), TransactionValidityError> {
    use frame_support::{
        dispatch::Pays,
        traits::{
            ReservableCurrency,
            tokens::{WithdrawConsequence, fungible::Inspect},
        },
    };
    use sp_runtime::traits::{Saturating, Zero};

    let account_info = frame_system::Account::<Runtime>::get(account);
    let tx_nonce = extension.0.5.0;
    if tx_nonce < account_info.nonce {
        return Err(InvalidTransaction::Stale.into());
    }
    if tx_nonce.checked_add(1).is_none() {
        return Err(InvalidTransaction::ExhaustsResources.into());
    }
    // Check economic provider backing only — never treat a nonce-retention
    // `sufficients` reference on a drained account as backing for unguarded
    // fee-free or Sudo calls.
    let has_provider_backing = !account_info.providers.is_zero();
    if !has_provider_backing
        && matches!(call, RuntimeCall::Sudo(_))
        && pallet_sudo::Key::<Runtime>::get().as_ref() != Some(account)
    {
        return Err(InvalidTransaction::BadSigner.into());
    }
    if !extra_reserve.is_zero()
        && !<crate::Balances as ReservableCurrency<AccountId>>::can_reserve(account, extra_reserve)
    {
        return Err(InvalidTransaction::Payment.into());
    }
    if info.pays_fee == Pays::Yes {
        let (fee_payer, tip) = extension.1.0.pre_admit_fee_payer_and_tip(account, call);
        // Mirror `UncheckedExtrinsic::get_dispatch_info()` +
        // `AccountTxExtension::weight()` + `ChargeTransactionPaymentWrapper::validate`
        // so pre-admission prices the exact fee validation will withdraw.
        let mut full_info = *info;
        full_info.extension_weight = extension.weight(call).saturating_add(auth_weight);
        let discount = <Runtime as crate::transaction_payment_wrapper::FeeWeightDiscount<
            RuntimeCall,
        >>::fee_weight_discount(call, &full_info);
        let fee_info = crate::transaction_payment_wrapper::fee_dispatch_info(&full_info, discount);
        let exact_fee =
            pallet_transaction_payment::Pallet::<Runtime>::compute_fee(encoded_len, &fee_info, tip);
        let combined_tao = if fee_payer == *account {
            exact_fee.saturating_add(extra_reserve)
        } else {
            exact_fee
        };
        if !combined_tao.is_zero() {
            let can_pay_tao = matches!(
                <crate::Balances as Inspect<AccountId>>::can_withdraw(&fee_payer, combined_tao),
                WithdrawConsequence::Success
            );
            if !can_pay_tao {
                if !extra_reserve.is_zero() && fee_payer == *account {
                    // Registration deposit must come from native TAO, so check whether
                    // fee_payer can cover exact_fee via alpha AND account can reserve deposit.
                    let alpha_ineligible = matches!(
                        subtensor_transaction_fee::SubtensorTxFeeHandler::<
                            crate::Balances,
                            subtensor_transaction_fee::TransactionFeeHandler<Runtime>,
                        >::can_pre_admit_alpha_fee::<Runtime>(
                            &fee_payer, call, exact_fee
                        ),
                        subtensor_transaction_fee::AlphaPreAdmit::Ineligible
                    );
                    if alpha_ineligible {
                        return Err(InvalidTransaction::Payment.into());
                    }
                } else if matches!(
                    subtensor_transaction_fee::SubtensorTxFeeHandler::<
                        crate::Balances,
                        subtensor_transaction_fee::TransactionFeeHandler<Runtime>,
                    >::can_pre_admit_alpha_fee::<Runtime>(
                        &fee_payer, call, exact_fee
                    ),
                    subtensor_transaction_fee::AlphaPreAdmit::Ineligible
                ) {
                    return Err(InvalidTransaction::Payment.into());
                }
            }
        } else if fee_payer == *account
            && !has_provider_backing
            && pallet_subtensor::StakingHotkeys::<Runtime>::decode_len(account).unwrap_or(0) == 0
        {
            return Err(InvalidTransaction::Payment.into());
        }
    } else if !has_provider_backing && !sudo_override {
        // Apply call-specific fee-free guards whenever the signer lacks an
        // economic provider reference (including drained accounts retaining
        // only a nonce-retention `sufficients` reference).
        pallet_subtensor::SubtensorTransactionExtension::<Runtime>::pre_admit_fee_free_call(
            account, call,
        )?;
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
                let info = xt.0.function.get_dispatch_info();
                let encoded_len =
                    ensure_within_block_length(address, signature, extension, call_len, &info)?;
                let max_block = <Runtime as frame_system::Config>::BlockWeights::get().max_block;
                let sudo_override =
                    crate::hashed_auth::is_active_sudo_call(&account, &xt.0.function);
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
                            if !sudo_override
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
                            let extra_reserve = if sudo_override {
                                crate::TaoBalance::new(0)
                            } else {
                                pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::get()
                            };
                            pre_admit_stateless_pq(
                                &account,
                                &xt.0.function,
                                &extension.0,
                                &info,
                                encoded_len,
                                auth_weight,
                                extra_reserve,
                                sudo_override,
                            )?;
                            // Verify the cheap classical signature BEFORE `can_auto_register`
                            // runs the all-subnet alias availability check.
                            if !signature.verify(
                                signing_hash(address, &xt.0.function, &extension.0)?.as_slice(),
                                &AccountId::new(address.public_key),
                            ) {
                                return Err(InvalidTransaction::BadProof.into());
                            }
                        }
                        crate::HashedAccounts::check_authorization_with_override(
                            &account,
                            address.scheme,
                            &address.public_key,
                            address.generation,
                            address.next_commitment,
                            sudo_override,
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
                        if !sudo_override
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
                        let is_fixed = subtensor_hashed::falcon::is_fixed_profile(header.algorithm);
                        let is_unregistered_rotating =
                            !is_fixed && !crate::HashedAccounts::is_registered_mldsa(&account);
                        if is_fixed || is_unregistered_rotating {
                            if header.generation != 0 {
                                return Err(InvalidTransaction::BadProof.into());
                            }
                            let extra_reserve = if is_unregistered_rotating && !sudo_override {
                                pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::get()
                            } else {
                                crate::TaoBalance::new(0)
                            };
                            pre_admit_stateless_pq(
                                &account,
                                &xt.0.function,
                                &extension.0,
                                &info,
                                encoded_len,
                                auth_weight,
                                extra_reserve,
                                sudo_override,
                            )?;
                        }
                        let ticket =
                            crate::HashedAccounts::check_mldsa_authorization_with_override(
                                &account,
                                header.algorithm,
                                &header.public_key,
                                header.generation,
                                header.next_commitment,
                                sudo_override,
                            )
                            .map_err(|_| InvalidTransaction::BadProof)?;
                        let address = subtensor_hashed::falcon::SignerAddress::from_bytes(bytes)
                            .map_err(|_| InvalidTransaction::BadProof)?;
                        let payload = (&xt.0.function, &extension.0, extension.0.implicit()?);
                        if !address.verify_signature_encoded(&payload) {
                            return Err(InvalidTransaction::BadProof.into());
                        }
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
                        if !sudo_override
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
                        let is_fixed = header.algorithm == subtensor_hashed::mldsa::FIXED_ALGORITHM;
                        let is_unregistered_rotating =
                            !is_fixed && !crate::HashedAccounts::is_registered_mldsa(&account);
                        if is_fixed || is_unregistered_rotating {
                            if header.generation != 0 {
                                return Err(InvalidTransaction::BadProof.into());
                            }
                            let extra_reserve = if is_unregistered_rotating && !sudo_override {
                                pallet_hashed_accounts::HashedAccountRegistrationDeposit::<Runtime>::get()
                            } else {
                                crate::TaoBalance::new(0)
                            };
                            pre_admit_stateless_pq(
                                &account,
                                &xt.0.function,
                                &extension.0,
                                &info,
                                encoded_len,
                                auth_weight,
                                extra_reserve,
                                sudo_override,
                            )?;
                        }
                        let ticket =
                            crate::HashedAccounts::check_mldsa_authorization_with_override(
                                &account,
                                header.algorithm,
                                &header.public_key,
                                header.generation,
                                header.next_commitment,
                                sudo_override,
                            )
                            .map_err(|_| InvalidTransaction::BadProof)?;
                        let address = subtensor_hashed::mldsa::SignerAddress::from_bytes(bytes)
                            .map_err(|_| InvalidTransaction::BadProof)?;
                        let payload = (&xt.0.function, &extension.0, extension.0.implicit()?);
                        if !address.verify_signature_encoded(&payload) {
                            return Err(InvalidTransaction::BadProof.into());
                        }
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
impl Applyable for CheckedExtrinsic {
    type Call = RuntimeCall;
    fn validate<U: ValidateUnsigned<Call = RuntimeCall>>(
        &self,
        source: TransactionSource,
        info: &DispatchInfoOf<RuntimeCall>,
        len: usize,
    ) -> TransactionValidity {
        self.0.validate::<U>(source, info, len)
    }
    fn apply<U: ValidateUnsigned<Call = RuntimeCall>>(
        self,
        info: &DispatchInfoOf<RuntimeCall>,
        len: usize,
    ) -> sp_runtime::ApplyExtrinsicResultWithInfo<PostDispatchInfoOf<RuntimeCall>> {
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
    }
    fn call(&self) -> &RuntimeCall {
        &self.0.function
    }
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
    let RuntimeCall::MevShield(call) = xt.0.function else {
        return None;
    };
    stp_shield::ShieldedTransaction::parse(crate::MevShield::carrier_ciphertext(&call)?)
}
