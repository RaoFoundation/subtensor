// Customized from the original implementation in the Polkadot SDK.
// https://github.com/paritytech/polkadot-sdk/blob/b600af050d6b6c8da59ae2a2a793ee2d8827ab1e/substrate/frame/system/src/extensions/check_nonce.rs

use crate::transaction_payment_wrapper::{ColdkeyFeeCallFilter, resolve_sponsored_fee_payer};
use codec::{Decode, DecodeWithMemTracking, Encode};
use frame_support::{
    RuntimeDebugNoBound,
    dispatch::{DispatchInfo, Pays},
    traits::{Get, IsSubType},
};
use frame_system::Config;
use pallet_subtensor_proxy as pallet_proxy;
use pallet_subtensor_utility as pallet_utility;
use scale_info::TypeInfo;
use sp_runtime::{
    DispatchResult, Saturating, Weight,
    traits::{
        AsSystemOriginSigner, CheckedAdd, DispatchInfoOf, Dispatchable, One, PostDispatchInfoOf,
        TransactionExtension, ValidateResult, Zero,
    },
    transaction_validity::{
        InvalidTransaction, TransactionLongevity, TransactionSource, TransactionValidityError,
        ValidTransaction,
    },
};
use sp_std::vec;
use subtensor_macros::freeze_struct;

/// Nonce check and increment to give replay protection for transactions.
///
/// # Transaction Validity
///
/// This extension affects `requires` and `provides` tags of validity, but DOES NOT
/// set the `priority` field. Make sure that AT LEAST one of the transaction extension sets
/// some kind of priority upon validating transactions.
///
/// The preparation step assumes that the nonce information has not changed since the validation
/// step. This means that other extensions ahead of `CheckNonce` in the pipeline must not alter the
/// nonce during their own preparation step, or else the transaction may be rejected during dispatch
/// or lead to an inconsistent account state..
#[freeze_struct("cc77e8303313108b")]
#[derive(Encode, Decode, DecodeWithMemTracking, Clone, Eq, PartialEq, TypeInfo)]
#[scale_info(skip_type_params(T))]
pub struct CheckNonce<T: Config>(#[codec(compact)] pub T::Nonce);

impl<T: Config> CheckNonce<T> {
    /// utility constructor. Used only in client/factory code.
    pub fn from(nonce: T::Nonce) -> Self {
        Self(nonce)
    }
}

impl<T: Config + pallet_subtensor::Config> CheckNonce<T> {
    /// Whether `who` holds alpha stake on any hotkey.
    ///
    /// A coldkey that received stake (e.g. via `transfer_stake`) but never held
    /// TAO has no provider or sufficient reference, yet the transaction-fee
    /// handler can charge its fee by unstaking alpha (`fees_in_alpha`). Without
    /// this escape hatch such an account is stuck: every signed extrinsic —
    /// including the `remove_stake` that would give it TAO — dies here with
    /// `Payment` before fee logic even runs.
    ///
    /// `StakingHotkeys` may retain hotkeys whose stake has since dropped to
    /// zero, so this can over-approximate. That is safe: passing this guard
    /// only admits the transaction to fee validation, where an account that
    /// cannot actually pay (in TAO or alpha) is still rejected before any
    /// nonce storage is written.
    fn holds_alpha_stake(who: &<T as Config>::AccountId) -> bool {
        pallet_subtensor::StakingHotkeys::<T>::decode_len(who).unwrap_or(0) > 0
    }
}

impl<T> CheckNonce<T>
where
    T: Config
        + pallet_proxy::Config
        + pallet_utility::Config
        + pallet_subtensor::Config
        + ColdkeyFeeCallFilter<<T as Config>::RuntimeCall>,
    <T as Config>::RuntimeCall:
        IsSubType<pallet_proxy::Call<T>> + IsSubType<pallet_utility::Call<T>>,
{
    /// Whether an account other than `who` pays this call's fee.
    ///
    /// A delegate whose real account opted in with `RealPaysFee`, or a hotkey whose
    /// coldkey pays for an allow-listed call, needs no TAO and so may hold no account
    /// reference. It uses the same resolver as `ChargeTransactionPaymentWrapper`, so
    /// "someone else pays" has a single definition.
    ///
    /// Passing this guard is safe for the same reason as [`Self::holds_alpha_stake`]:
    /// the fee wrapper validates that the resolved payer can cover the fee before
    /// `prepare` writes any nonce or account storage. `prepare` then gives the signer
    /// a permanent sufficient reference, so its nonce survives later balance changes.
    fn fee_paid_by_another(
        who: &<T as Config>::AccountId,
        call: &<T as Config>::RuntimeCall,
    ) -> bool {
        resolve_sponsored_fee_payer::<T>(call, who).is_some_and(|payer| payer != *who)
    }
}

impl<T: Config> sp_std::fmt::Debug for CheckNonce<T> {
    #[cfg(feature = "std")]
    fn fmt(&self, f: &mut sp_std::fmt::Formatter) -> sp_std::fmt::Result {
        write!(f, "CheckNonce({})", self.0)
    }

    #[cfg(not(feature = "std"))]
    fn fmt(&self, _: &mut sp_std::fmt::Formatter) -> sp_std::fmt::Result {
        Ok(())
    }
}

/// Operation to perform from `validate` to `prepare` in [`CheckNonce`] transaction extension.
#[derive(RuntimeDebugNoBound)]
pub enum Val<T: Config> {
    /// Account and its nonce to check for.
    CheckNonce((T::AccountId, T::Nonce)),
    /// Weight to refund.
    Refund(Weight),
}

/// Operation to perform from `prepare` to `post_dispatch_details` in [`CheckNonce`] transaction
/// extension.
#[derive(RuntimeDebugNoBound)]
pub enum Pre {
    /// The transaction extension weight should not be refunded.
    NonceChecked,
    /// The transaction extension weight should be refunded.
    Refund(Weight),
}

impl<T> TransactionExtension<<T as Config>::RuntimeCall> for CheckNonce<T>
where
    T: Config
        + pallet_proxy::Config
        + pallet_utility::Config
        + pallet_subtensor::Config
        + ColdkeyFeeCallFilter<<T as Config>::RuntimeCall>,
    <T as Config>::RuntimeCall: Dispatchable<Info = DispatchInfo>
        + IsSubType<pallet_proxy::Call<T>>
        + IsSubType<pallet_utility::Call<T>>,
    <<T as Config>::RuntimeCall as Dispatchable>::RuntimeOrigin:
        AsSystemOriginSigner<<T as Config>::AccountId> + Clone,
{
    const IDENTIFIER: &'static str = "CheckNonce";
    type Implicit = ();
    type Val = Val<T>;
    type Pre = Pre;

    fn weight(&self, _: &<T as Config>::RuntimeCall) -> Weight {
        // Account for the account-nonce storage ops the extension performs on
        // signed transactions: one `Account::get` read in `validate`, plus one
        // `Account::mutate` (read + write) in `prepare` to bump the nonce, plus
        // the worst-case `StakingHotkeys` length read for reference-less
        // signers. Non-signed calls refund this weight in full via
        // `Val::Refund`.
        //
        // Reference-less signers also resolve their fee payer (`RealPaysFee` /
        // `Owner` reads). Those keys are counted once in
        // `ChargeTransactionPaymentWrapper::weight`, which reads the same keys in
        // the same transaction; they are deliberately not added here, because
        // declared extension weight is not deduplicated and would raise the fee
        // of every signed transaction.
        <T as Config>::DbWeight::get().reads_writes(3, 1)
    }

    fn validate(
        &self,
        origin: <T as Config>::RuntimeOrigin,
        call: &<T as Config>::RuntimeCall,
        info: &DispatchInfoOf<<T as Config>::RuntimeCall>,
        _len: usize,
        _self_implicit: Self::Implicit,
        _inherited_implication: &impl Encode,
        _source: TransactionSource,
    ) -> ValidateResult<Self::Val, <T as Config>::RuntimeCall> {
        let Some(who) = origin.as_system_origin_signer() else {
            return Ok((Default::default(), Val::Refund(self.weight(call)), origin));
        };
        let account = frame_system::Account::<T>::get(who);
        if info.pays_fee == Pays::Yes
            && account.providers.is_zero()
            && account.sufficients.is_zero()
            && !Self::holds_alpha_stake(who)
            && !Self::fee_paid_by_another(who, call)
        {
            // Nonce storage not paid for
            return Err(InvalidTransaction::Payment.into());
        }
        if self.0 < account.nonce {
            return Err(InvalidTransaction::Stale.into());
        }
        if self.0.checked_add(&One::one()).is_none() {
            return Err(InvalidTransaction::ExhaustsResources.into());
        }

        let provides = vec![Encode::encode(&(&who, self.0))];
        let requires = if account.nonce < self.0 {
            vec![Encode::encode(&(&who, self.0.saturating_sub(One::one())))]
        } else {
            vec![]
        };

        let validity = ValidTransaction {
            priority: 0,
            requires,
            provides,
            longevity: TransactionLongevity::MAX,
            propagate: true,
        };

        Ok((
            validity,
            Val::CheckNonce((who.clone(), account.nonce)),
            origin,
        ))
    }

    fn prepare(
        self,
        val: Self::Val,
        _origin: &<T as Config>::RuntimeOrigin,
        _call: &<T as Config>::RuntimeCall,
        _info: &DispatchInfoOf<<T as Config>::RuntimeCall>,
        _len: usize,
    ) -> Result<Self::Pre, TransactionValidityError> {
        let (who, mut nonce) = match val {
            Val::CheckNonce((who, nonce)) => (who, nonce),
            Val::Refund(weight) => return Ok(Pre::Refund(weight)),
        };

        // `self.0 < nonce` already checked in `validate`.
        if self.0 > nonce {
            return Err(InvalidTransaction::Future.into());
        }
        nonce = nonce
            .checked_add(&One::one())
            .ok_or(InvalidTransaction::ExhaustsResources)?;
        frame_system::Account::<T>::mutate(&who, |account| {
            if account.providers.is_zero() && account.sufficients.is_zero() {
                // A signer admitted without a provider reference (`Pays::No` call,
                // alpha-paid fee, or a fee another account pays) would otherwise hold
                // its nonce in an account that any balance write can remove, resetting
                // the nonce and making its earlier
                // signed extrinsics valid again. Hold a self-sufficient reference so the
                // account, and with it the nonce, survives every balance change.
                account.sufficients = One::one();
                frame_system::Pallet::<T>::on_created_account(who.clone(), account);
            }
            account.nonce = nonce;
        });
        Ok(Pre::NonceChecked)
    }

    fn post_dispatch_details(
        pre: Self::Pre,
        _info: &DispatchInfo,
        _post_info: &PostDispatchInfoOf<<T as Config>::RuntimeCall>,
        _len: usize,
        _result: &DispatchResult,
    ) -> Result<Weight, TransactionValidityError> {
        match pre {
            Pre::NonceChecked => Ok(Weight::zero()),
            Pre::Refund(weight) => Ok(weight),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::transaction_payment_wrapper::ChargeTransactionPaymentWrapper;
    use crate::{
        Balances, BuildStorage, Proxy, Runtime, RuntimeCall, RuntimeGenesisConfig, RuntimeOrigin,
    };
    use frame_support::assert_ok;
    use frame_support::dispatch::GetDispatchInfo;
    use frame_support::traits::fungible::{Inspect, Mutate};
    use frame_support::traits::tokens::Preservation;
    use frame_system::RawOrigin;
    use sp_runtime::traits::{DispatchTransaction, TxBaseImplication, Zero};
    use subtensor_runtime_common::{AccountId, NetUid, ProxyType, TaoBalance, Token};

    fn new_test_ext() -> sp_io::TestExternalities {
        let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
            .build_storage()
            .unwrap()
            .into();
        ext.execute_with(|| frame_system::Pallet::<Runtime>::set_block_number(1));
        ext
    }

    fn account_state(who: &AccountId) -> (bool, u32, u32, u32) {
        let exists = frame_system::Account::<Runtime>::contains_key(who);
        let account = frame_system::Account::<Runtime>::get(who);
        (
            exists,
            account.nonce,
            account.providers,
            account.sufficients,
        )
    }

    fn validate_and_prepare(
        who: &AccountId,
        nonce: u32,
        call: &RuntimeCall,
        info: &DispatchInfo,
    ) -> Result<(), TransactionValidityError> {
        CheckNonce::<Runtime>::from(nonce)
            .validate_and_prepare(RawOrigin::Signed(who.clone()).into(), call, info, 0, 0)
            .map(|_| ())
    }

    #[test]
    fn reference_less_signer_keeps_its_nonce_through_a_full_balance_drain() {
        new_test_ext().execute_with(|| {
            let signer = AccountId::from([7_u8; 32]);
            let sink = AccountId::from([8_u8; 32]);
            let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
            let mut info = call.get_dispatch_info();
            info.pays_fee = Pays::No;
            assert_eq!(account_state(&signer), (false, 0, 0, 0));

            // A `Pays::No` call from a key with no references is admitted; the nonce
            // write must leave the account with a reference of its own.
            assert_ok!(validate_and_prepare(&signer, 0, &call, &info));
            assert_eq!(account_state(&signer), (true, 1, 0, 1));

            // Receiving TAO and then moving all of it out (the shape of a dispatch that
            // credits and drains the signer) no longer removes the account.
            let ed = <Runtime as pallet_balances::Config>::ExistentialDeposit::get();
            let amount = TaoBalance::from(ed.to_u64() * 10);
            assert_ok!(Balances::mint_into(&signer, amount));
            assert_eq!(account_state(&signer), (true, 1, 1, 1));
            assert_ok!(Balances::transfer(
                &signer,
                &sink,
                amount,
                Preservation::Expendable
            ));
            assert_eq!(Balances::free_balance(&signer), TaoBalance::ZERO);
            assert_eq!(account_state(&signer), (true, 1, 0, 1));

            // The identical signed extrinsic is stale.
            assert_eq!(
                validate_and_prepare(&signer, 0, &call, &info),
                Err(InvalidTransaction::Stale.into())
            );
            assert_ok!(validate_and_prepare(&signer, 1, &call, &info));
            assert_eq!(account_state(&signer), (true, 2, 0, 1));
        });
    }

    #[test]
    fn funded_signer_does_not_gain_an_extra_reference() {
        new_test_ext().execute_with(|| {
            let signer = AccountId::from([9_u8; 32]);
            let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
            let info = call.get_dispatch_info();
            let ed = <Runtime as pallet_balances::Config>::ExistentialDeposit::get();
            assert_ok!(Balances::mint_into(
                &signer,
                TaoBalance::from(ed.to_u64() * 10)
            ));
            assert_eq!(account_state(&signer), (true, 0, 1, 0));

            assert_ok!(validate_and_prepare(&signer, 0, &call, &info));
            assert_eq!(account_state(&signer), (true, 1, 1, 0));
        });
    }

    #[test]
    fn check_nonce_weight_accounts_for_account_storage_ops() {
        let ext = CheckNonce::<Runtime>::from(<<Runtime as frame_system::Config>::Nonce>::zero());
        let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
        // validate performs one `Account::get` read plus, for reference-less
        // signers, one `StakingHotkeys` length read; prepare performs one
        // `Account::mutate` (read + write). The declared extension weight must
        // reflect those ops, not zero.
        let expected = <Runtime as frame_system::Config>::DbWeight::get().reads_writes(3, 1);
        assert_eq!(ext.weight(&call), expected);
        assert!(!ext.weight(&call).is_zero());
    }

    // ------------------------------------------------------------------
    // Signers whose fee another account pays
    // ------------------------------------------------------------------

    const SIGNER: [u8; 32] = [20_u8; 32];
    const REAL_A: [u8; 32] = [21_u8; 32];
    const REAL_B: [u8; 32] = [22_u8; 32];
    const REAL_C: [u8; 32] = [23_u8; 32];

    fn acct(bytes: [u8; 32]) -> AccountId {
        AccountId::from(bytes)
    }

    fn fund(who: &AccountId) {
        assert_ok!(Balances::mint_into(
            who,
            TaoBalance::new(1_000_000_000_000_u64)
        ));
    }

    fn remark() -> RuntimeCall {
        RuntimeCall::System(frame_system::Call::remark { remark: vec![1] })
    }

    fn proxy(real: [u8; 32], inner: RuntimeCall) -> RuntimeCall {
        RuntimeCall::Proxy(pallet_proxy::Call::proxy {
            real: acct(real).into(),
            force_proxy_type: None,
            call: Box::new(inner),
        })
    }

    fn batch(calls: Vec<RuntimeCall>) -> RuntimeCall {
        RuntimeCall::Utility(pallet_utility::Call::batch { calls })
    }

    /// `real` (funded) registers `delegate` as an `Any` proxy, optionally paying its fees.
    fn add_proxy(real: [u8; 32], delegate: [u8; 32], real_pays_fee: bool) {
        let real = acct(real);
        if Balances::balance(&real).is_zero() {
            fund(&real);
        }
        assert_ok!(Proxy::add_proxy(
            RuntimeOrigin::signed(real.clone()),
            acct(delegate).into(),
            ProxyType::Any,
            0,
        ));
        if real_pays_fee {
            assert_ok!(Proxy::set_real_pays_fee(
                RuntimeOrigin::signed(real),
                acct(delegate).into(),
                true,
            ));
        }
    }

    fn pays_yes(call: &RuntimeCall) -> DispatchInfo {
        let mut info = call.get_dispatch_info();
        info.pays_fee = Pays::Yes;
        info
    }

    /// `CheckNonce` followed by the fee wrapper, the order they run in `TxExtension`.
    fn nonce_then_fee(
        who: &AccountId,
        nonce: u32,
        call: &RuntimeCall,
        info: &DispatchInfo,
    ) -> Result<(), TransactionValidityError> {
        (
            CheckNonce::<Runtime>::from(nonce),
            ChargeTransactionPaymentWrapper::<Runtime>::new(TaoBalance::ZERO),
        )
            .validate_and_prepare(RawOrigin::Signed(who.clone()).into(), call, info, 0, 0)
            .map(|_| ())
    }

    /// The account the fee wrapper would charge, if its validation succeeds.
    fn wrapper_fee_payer(who: &AccountId, call: &RuntimeCall) -> Option<AccountId> {
        let (_, val, _) = ChargeTransactionPaymentWrapper::<Runtime>::new(TaoBalance::ZERO)
            .validate(
                RawOrigin::Signed(who.clone()).into(),
                call,
                &pays_yes(call),
                0,
                (),
                &TxBaseImplication(()),
                TransactionSource::External,
            )
            .ok()?;
        match val {
            pallet_transaction_payment::Val::Charge { who, .. } => Some(who),
            _ => None,
        }
    }

    fn check_nonce_admits(who: &AccountId, call: &RuntimeCall) -> bool {
        CheckNonce::<Runtime>::from(0)
            .validate(
                RawOrigin::Signed(who.clone()).into(),
                call,
                &pays_yes(call),
                0,
                (),
                &TxBaseImplication(()),
                TransactionSource::External,
            )
            .is_ok()
    }

    /// `CheckNonce` admits a reference-less signer exactly when the fee wrapper charges an
    /// account other than the signer, and both resolve the same payer, across direct,
    /// nested and batched proxies.
    #[test]
    fn check_nonce_and_fee_wrapper_agree_on_who_pays() {
        type Setup = fn();
        let cases: Vec<(&str, Setup, RuntimeCall, Option<[u8; 32]>)> = vec![
            ("no proxy", || {}, remark(), None),
            (
                "proxy without opt-in",
                || add_proxy(REAL_A, SIGNER, false),
                proxy(REAL_A, remark()),
                None,
            ),
            (
                "proxy with opt-in",
                || add_proxy(REAL_A, SIGNER, true),
                proxy(REAL_A, remark()),
                Some(REAL_A),
            ),
            (
                "announced proxy",
                || add_proxy(REAL_A, SIGNER, true),
                RuntimeCall::Proxy(pallet_proxy::Call::proxy_announced {
                    delegate: acct(SIGNER).into(),
                    real: acct(REAL_A).into(),
                    force_proxy_type: None,
                    call: Box::new(remark()),
                }),
                None,
            ),
            (
                "two levels, both opted in",
                || {
                    add_proxy(REAL_A, SIGNER, true);
                    add_proxy(REAL_B, REAL_A, true);
                },
                proxy(REAL_A, proxy(REAL_B, remark())),
                Some(REAL_B),
            ),
            (
                "two levels, only inner opted in",
                || {
                    add_proxy(REAL_A, SIGNER, false);
                    add_proxy(REAL_B, REAL_A, true);
                },
                proxy(REAL_A, proxy(REAL_B, remark())),
                None,
            ),
            (
                "three levels, all opted in",
                || {
                    add_proxy(REAL_A, SIGNER, true);
                    add_proxy(REAL_B, REAL_A, true);
                    add_proxy(REAL_C, REAL_B, true);
                },
                proxy(REAL_A, proxy(REAL_B, proxy(REAL_C, remark()))),
                Some(REAL_C),
            ),
            (
                "homogeneous batch",
                || {
                    add_proxy(REAL_A, SIGNER, true);
                    add_proxy(REAL_B, REAL_A, true);
                },
                proxy(
                    REAL_A,
                    batch(vec![proxy(REAL_B, remark()), proxy(REAL_B, remark())]),
                ),
                Some(REAL_B),
            ),
            (
                "mixed batch",
                || {
                    add_proxy(REAL_A, SIGNER, true);
                    add_proxy(REAL_B, REAL_A, true);
                    add_proxy(REAL_C, REAL_A, true);
                },
                proxy(
                    REAL_A,
                    batch(vec![proxy(REAL_B, remark()), proxy(REAL_C, remark())]),
                ),
                Some(REAL_A),
            ),
        ];

        for (name, setup, call, expected) in cases {
            new_test_ext().execute_with(|| {
                setup();
                let signer = acct(SIGNER);
                assert_eq!(account_state(&signer), (false, 0, 0, 0), "{name}");
                let expected = expected.map(acct);

                assert_eq!(wrapper_fee_payer(&signer, &call), expected, "{name}");
                assert_eq!(
                    check_nonce_admits(&signer, &call),
                    expected.is_some(),
                    "{name}"
                );
                assert_eq!(
                    resolve_sponsored_fee_payer::<Runtime>(&call, &signer),
                    expected,
                    "{name}"
                );
            });
        }
    }

    /// A tokenless delegate whose real account pays passes both extensions; the real
    /// account is charged and the delegate keeps a sufficient reference for its nonce.
    #[test]
    fn real_pays_fee_admits_reference_less_delegate_and_charges_real() {
        new_test_ext().execute_with(|| {
            add_proxy(REAL_A, SIGNER, true);
            let (signer, real) = (acct(SIGNER), acct(REAL_A));
            let call = proxy(REAL_A, remark());
            let real_before = Balances::balance(&real);

            assert_ok!(nonce_then_fee(&signer, 0, &call, &pays_yes(&call)));

            assert_eq!(account_state(&signer), (true, 1, 0, 1));
            assert_eq!(Balances::balance(&signer), TaoBalance::ZERO);
            assert!(Balances::balance(&real) < real_before);
        });
    }

    /// Owned hotkeys on the coldkey-pays list need no reference even when the call is
    /// `Pays::Yes`; the owning coldkey is charged.
    #[test]
    fn coldkey_pays_fee_admits_reference_less_hotkey_for_pays_yes_call() {
        new_test_ext().execute_with(|| {
            let (hotkey, coldkey) = (acct(SIGNER), acct(REAL_A));
            fund(&coldkey);
            pallet_subtensor::Owner::<Runtime>::insert(&hotkey, &coldkey);
            let call = RuntimeCall::SubtensorModule(pallet_subtensor::Call::set_weights {
                netuid: NetUid::from(1),
                dests: vec![0],
                weights: vec![1],
                version_key: 0,
            });
            let info = pays_yes(&call);
            let coldkey_before = Balances::balance(&coldkey);

            assert_ok!(validate_and_prepare(&hotkey, 0, &call, &info));
            assert_eq!(account_state(&hotkey), (true, 1, 0, 1));

            assert_ok!(nonce_then_fee(&hotkey, 1, &call, &info));
            assert_eq!(account_state(&hotkey), (true, 2, 0, 1));
            assert_eq!(Balances::balance(&hotkey), TaoBalance::ZERO);
            assert!(Balances::balance(&coldkey) < coldkey_before);
        });
    }

    /// Without a paying relationship, a reference-less signer is still rejected.
    #[test]
    fn reference_less_signer_paying_its_own_fee_is_still_rejected() {
        new_test_ext().execute_with(|| {
            let signer = acct(SIGNER);
            let payment = Err(InvalidTransaction::Payment.into());

            // Hotkey with no owner, and an owned hotkey on a call the coldkey does not pay for.
            let set_weights = RuntimeCall::SubtensorModule(pallet_subtensor::Call::set_weights {
                netuid: NetUid::from(1),
                dests: vec![0],
                weights: vec![1],
                version_key: 0,
            });
            assert_eq!(
                validate_and_prepare(&signer, 0, &set_weights, &pays_yes(&set_weights)),
                payment
            );
            pallet_subtensor::Owner::<Runtime>::insert(&signer, acct(REAL_A));
            fund(&acct(REAL_A));
            assert_eq!(
                validate_and_prepare(&signer, 0, &remark(), &pays_yes(&remark())),
                payment
            );
            pallet_subtensor::Owner::<Runtime>::remove(&signer);

            // A hotkey that owns itself is its own payer.
            pallet_subtensor::Owner::<Runtime>::insert(&signer, &signer);
            assert_eq!(
                validate_and_prepare(&signer, 0, &set_weights, &pays_yes(&set_weights)),
                payment
            );
            pallet_subtensor::Owner::<Runtime>::remove(&signer);

            // Real account that has not opted in for this delegate.
            add_proxy(REAL_B, SIGNER, false);
            let call = proxy(REAL_B, remark());
            assert_eq!(
                validate_and_prepare(&signer, 0, &call, &pays_yes(&call)),
                payment
            );
            assert_eq!(account_state(&signer), (false, 0, 0, 0));
        });
    }

    /// Ending the paying relationship ends the exemption.
    #[test]
    fn removed_real_pays_fee_relationship_no_longer_admits_reference_less_signer() {
        let payment: Result<(), TransactionValidityError> = Err(InvalidTransaction::Payment.into());
        let call = proxy(REAL_A, remark());
        let revocations: [(&str, fn()); 3] = [
            ("set_real_pays_fee(false)", || {
                assert_ok!(Proxy::set_real_pays_fee(
                    RuntimeOrigin::signed(acct(REAL_A)),
                    acct(SIGNER).into(),
                    false,
                ));
            }),
            ("remove_proxy", || {
                assert_ok!(Proxy::remove_proxy(
                    RuntimeOrigin::signed(acct(REAL_A)),
                    acct(SIGNER).into(),
                    ProxyType::Any,
                    0,
                ));
            }),
            ("remove_proxies", || {
                assert_ok!(Proxy::remove_proxies(RuntimeOrigin::signed(acct(REAL_A))));
            }),
        ];
        for (name, revoke) in revocations {
            new_test_ext().execute_with(|| {
                add_proxy(REAL_A, SIGNER, true);
                assert!(check_nonce_admits(&acct(SIGNER), &call), "{name}");
                revoke();
                assert_eq!(
                    validate_and_prepare(&acct(SIGNER), 0, &call, &pays_yes(&call)),
                    payment,
                    "{name}"
                );
                assert_eq!(account_state(&acct(SIGNER)), (false, 0, 0, 0), "{name}");
            });
        }
    }

    /// If the resolved payer cannot cover the fee, the fee wrapper rejects in validation
    /// and no account or nonce storage is left behind for the signer.
    #[test]
    fn unaffordable_sponsored_fee_leaves_no_signer_storage() {
        new_test_ext().execute_with(|| {
            add_proxy(REAL_A, SIGNER, true);
            let real = acct(REAL_A);
            let ed = <Runtime as pallet_balances::Config>::ExistentialDeposit::get();
            // Leave the real account at the existential deposit, unable to pay any fee.
            let spare = Balances::balance(&real).saturating_sub(ed);
            assert_ok!(Balances::transfer(
                &real,
                &acct(REAL_B),
                spare,
                Preservation::Expendable
            ));
            let call = proxy(REAL_A, remark());

            assert_eq!(
                nonce_then_fee(&acct(SIGNER), 0, &call, &pays_yes(&call)),
                Err(InvalidTransaction::Payment.into())
            );
            assert_eq!(account_state(&acct(SIGNER)), (false, 0, 0, 0));
        });
    }
}
