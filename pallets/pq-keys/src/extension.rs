use crate::{Config, WeightInfo};
use codec::{Decode, DecodeWithMemTracking, Encode};
use frame_support::{
    dispatch::{DispatchInfo, PostDispatchInfo},
    pallet_prelude::*,
    traits::{Contains, IsSubType},
    weights::Weight,
};
use scale_info::TypeInfo;
use sp_runtime::{
    traits::{
        AsSystemOriginSigner, DispatchInfoOf, DispatchOriginOf, Dispatchable, Implication,
        TransactionExtension, ValidateResult,
    },
    transaction_validity::{InvalidTransaction, TransactionSource, TransactionValidityError},
};

// State checks belong here because `Verify` alone cannot distinguish a raw signature's origin.
environmental::environmental!(pq_authorization: (PqAuthorization, Option<sp_runtime::AccountId32>));

/// The authorization kind used for the freeze policy and its verification weight.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PqAuthorization {
    #[default]
    Classical,
    /// Rolling NIST P-384 commitment verified through this pallet; still elliptic-curve
    /// based and therefore restricted to `FrozenEcAllowedCalls` and tipless during `EcFrozen`.
    P384Rolling,
    /// Direct binding verified through this pallet.
    PqKeys,
    /// ML-DSA or Falcon authorization verified by the hashed-accounts pallet.
    HashedPq,
    /// Migrated V1 rotating Sr25519/Ed25519 authorization verified by the hashed-accounts pallet.
    HashedRotating,
}

impl PqAuthorization {
    pub fn is_pq(self) -> bool {
        matches!(self, Self::PqKeys | Self::HashedPq | Self::HashedRotating)
    }
}

/// Set only by runtime code after it has verified the account authorization.
pub fn with_pq_authorization<R>(authorized: PqAuthorization, f: impl FnOnce() -> R) -> R {
    with_pq_authorization_for(authorized, None, f)
}

/// Set by runtime code with the exact authenticated outer signer account so
/// downstream origin checks cannot be satisfied by proxying an unbound account.
pub fn with_pq_authorization_for<R>(
    authorized: PqAuthorization,
    signer: Option<sp_runtime::AccountId32>,
    f: impl FnOnce() -> R,
) -> R {
    let mut state = (authorized, signer);
    pq_authorization::using(&mut state, f)
}

pub fn is_pq_keys_authorization() -> bool {
    pq_authorization::with(|(authorized, _)| *authorized == PqAuthorization::PqKeys)
        .unwrap_or(false)
}

pub fn is_p384_rolling_authorization() -> bool {
    pq_authorization::with(|(authorized, _)| *authorized == PqAuthorization::P384Rolling)
        .unwrap_or(false)
}

pub fn is_pq_keys_authorized_account(account: &sp_runtime::AccountId32) -> bool {
    pq_authorization::with(|(authorized, signer)| {
        *authorized == PqAuthorization::PqKeys && signer.as_ref() == Some(account)
    })
    .unwrap_or(false)
}

pub fn is_hashed_pq_authorization() -> bool {
    pq_authorization::with(|(authorized, _)| *authorized == PqAuthorization::HashedPq)
        .unwrap_or(false)
}

pub fn is_hashed_rotating_authorization() -> bool {
    pq_authorization::with(|(authorized, _)| *authorized == PqAuthorization::HashedRotating)
        .unwrap_or(false)
}

pub fn is_hashed_pq_authorized_account(account: &sp_runtime::AccountId32) -> bool {
    pq_authorization::with(|(authorized, signer)| {
        *authorized == PqAuthorization::HashedPq
            && match signer {
                Some(outer) => outer == account,
                None => true,
            }
    })
    .unwrap_or(false)
}

pub fn is_hashed_rotating_authorized_account(account: &sp_runtime::AccountId32) -> bool {
    pq_authorization::with(|(authorized, signer)| {
        *authorized == PqAuthorization::HashedRotating
            && match signer {
                Some(outer) => outer == account,
                None => true,
            }
    })
    .unwrap_or(false)
}

/// Checked at extrinsic verification time and committed after dispatch by the runtime.
#[derive(Clone, Debug, PartialEq)]
pub enum PreparedPqAuthorization {
    Roll {
        account: sp_runtime::AccountId32,
        next: crate::KeyCommitment,
    },
    Reveal {
        account: sp_runtime::AccountId32,
        public: sp_runtime::BoundedVec<u8, sp_runtime::traits::ConstU32<1952>>,
    },
}

#[derive(Default, Encode, Decode, DecodeWithMemTracking, Clone, Eq, PartialEq, TypeInfo)]
#[scale_info(skip_type_params(T))]
pub struct CheckPqBinding<T: Config + Send + Sync + TypeInfo>(PhantomData<T>);

impl<T: Config + Send + Sync + TypeInfo> sp_std::fmt::Debug for CheckPqBinding<T> {
    fn fmt(&self, f: &mut sp_std::fmt::Formatter<'_>) -> sp_std::fmt::Result {
        f.write_str("CheckPqBinding")
    }
}

impl<T: Config + Send + Sync + TypeInfo> CheckPqBinding<T> {
    pub fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T: Config + Send + Sync + TypeInfo>
    TransactionExtension<<T as frame_system::Config>::RuntimeCall> for CheckPqBinding<T>
where
    <T as frame_system::Config>::RuntimeCall:
        Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo> + IsSubType<crate::Call<T>>,
    <<T as frame_system::Config>::RuntimeCall as Dispatchable>::RuntimeOrigin:
        AsSystemOriginSigner<T::AccountId>,
{
    const IDENTIFIER: &'static str = "CheckPqBinding";
    type Implicit = ();
    type Val = ();
    type Pre = ();

    fn weight(&self, _call: &<T as frame_system::Config>::RuntimeCall) -> Weight {
        <T as crate::Config>::WeightInfo::check_pq_binding()
    }

    fn validate(
        &self,
        origin: DispatchOriginOf<<T as frame_system::Config>::RuntimeCall>,
        call: &<T as frame_system::Config>::RuntimeCall,
        _info: &DispatchInfoOf<<T as frame_system::Config>::RuntimeCall>,
        _len: usize,
        _self_implicit: Self::Implicit,
        _inherited_implication: &impl Implication,
        _source: TransactionSource,
    ) -> ValidateResult<Self::Val, <T as frame_system::Config>::RuntimeCall> {
        let Some(account) = origin.as_system_origin_signer() else {
            // Inherents, unsigned calls, and root governance are not EC authentication.
            return Ok((Default::default(), (), origin));
        };
        match pq_authorization::with(|(authorized, _)| *authorized).unwrap_or_default() {
            PqAuthorization::Classical => {
                // The freeze only stops value movement; non-value calls such as weight
                // setting and subnet hyperparameters stay available to classical keys.
                if crate::EcFrozen::<T>::get()
                    && !<T as crate::Config>::FrozenEcAllowedCalls::contains(call)
                {
                    return Err(InvalidTransaction::Call.into());
                }
                if crate::PqKeyOf::<T>::contains_key(account)
                    || crate::PqCommitmentOf::<T>::contains_key(account)
                    || crate::MigratedAccounts::<T>::contains_key(account)
                {
                    return Err(InvalidTransaction::BadSigner.into());
                }
            }
            PqAuthorization::HashedPq => {
                // A direct pallet-pq-keys binding or migration permanently supersedes any
                // stateless HashedAccounts ML-DSA/Falcon authorization.
                if crate::PqKeyOf::<T>::contains_key(account)
                    || crate::PqCommitmentOf::<T>::contains_key(account)
                    || crate::MigratedAccounts::<T>::contains_key(account)
                {
                    return Err(InvalidTransaction::BadSigner.into());
                }
            }
            PqAuthorization::HashedRotating => {
                if crate::PqKeyOf::<T>::contains_key(account)
                    || crate::PqCommitmentOf::<T>::contains_key(account)
                {
                    return Err(InvalidTransaction::BadSigner.into());
                }
            }
            PqAuthorization::P384Rolling => {
                if crate::EcFrozen::<T>::get()
                    && !<T as crate::Config>::FrozenEcAllowedCalls::contains(call)
                {
                    return Err(InvalidTransaction::Call.into());
                }
            }
            PqAuthorization::PqKeys => {}
        }
        Ok((Default::default(), (), origin))
    }

    fn prepare(
        self,
        _val: Self::Val,
        _origin: &DispatchOriginOf<<T as frame_system::Config>::RuntimeCall>,
        _call: &<T as frame_system::Config>::RuntimeCall,
        _info: &DispatchInfoOf<<T as frame_system::Config>::RuntimeCall>,
        _len: usize,
    ) -> Result<Self::Pre, TransactionValidityError> {
        Ok(())
    }
}

#[cfg(test)]
mod authorization_tests {
    use super::*;

    #[test]
    fn authorization_kind_controls_classical_policy_and_verification_weight() {
        for (kind, is_pq, needs_verification_weight) in [
            (PqAuthorization::Classical, false, false),
            (PqAuthorization::P384Rolling, false, false),
            (PqAuthorization::PqKeys, true, true),
            (PqAuthorization::HashedPq, true, false),
            (PqAuthorization::HashedRotating, true, false),
        ] {
            assert_eq!(kind.is_pq(), is_pq);
            assert_eq!(kind == PqAuthorization::PqKeys, needs_verification_weight);
        }
        assert_eq!(PqAuthorization::default(), PqAuthorization::Classical);
    }

    #[test]
    fn pq_keys_authorized_account_matches_only_exact_outer_signer() {
        let alice = sp_runtime::AccountId32::new([1u8; 32]);
        let bob = sp_runtime::AccountId32::new([2u8; 32]);
        assert!(!is_pq_keys_authorized_account(&alice));
        with_pq_authorization_for(PqAuthorization::PqKeys, None, || {
            assert!(!is_pq_keys_authorized_account(&alice));
        });
        with_pq_authorization_for(PqAuthorization::Classical, Some(alice.clone()), || {
            assert!(!is_pq_keys_authorized_account(&alice));
        });
        with_pq_authorization_for(PqAuthorization::HashedPq, Some(alice.clone()), || {
            assert!(!is_pq_keys_authorized_account(&alice));
        });
        with_pq_authorization_for(PqAuthorization::PqKeys, Some(alice.clone()), || {
            assert!(is_pq_keys_authorized_account(&alice));
            assert!(!is_pq_keys_authorized_account(&bob));
        });
    }
}
