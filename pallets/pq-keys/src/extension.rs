use crate::{Config, WeightInfo};
use codec::{Decode, DecodeWithMemTracking, Encode};
use frame_support::{
    dispatch::{DispatchInfo, PostDispatchInfo},
    pallet_prelude::*,
    traits::IsSubType,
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
environmental::environmental!(pq_authorization: PqAuthorization);

/// The authorization kind used for the freeze policy and its verification weight.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PqAuthorization {
    #[default]
    Classical,
    /// Direct binding verified through this pallet.
    PqKeys,
    /// ML-DSA or Falcon authorization verified by the hashed-accounts pallet.
    HashedPq,
}

impl PqAuthorization {
    pub fn is_pq(self) -> bool {
        self != Self::Classical
    }
}

/// Set only by runtime code after it has verified the account authorization.
pub fn with_pq_authorization<R>(mut authorized: PqAuthorization, f: impl FnOnce() -> R) -> R {
    pq_authorization::using(&mut authorized, f)
}

/// Checked at extrinsic verification time and committed after dispatch by the runtime.
#[derive(Clone, Debug, PartialEq)]
pub enum PreparedPqAuthorization {
    Roll {
        account: sp_runtime::AccountId32,
        next: sp_core::H256,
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

#[cfg(test)]
mod authorization_tests {
    use super::*;

    #[test]
    fn authorization_kind_controls_classical_policy_and_verification_weight() {
        for (kind, is_pq, needs_verification_weight) in [
            (PqAuthorization::Classical, false, false),
            (PqAuthorization::PqKeys, true, true),
            (PqAuthorization::HashedPq, true, false),
        ] {
            assert_eq!(kind.is_pq(), is_pq);
            assert_eq!(kind == PqAuthorization::PqKeys, needs_verification_weight);
        }
        assert_eq!(PqAuthorization::default(), PqAuthorization::Classical);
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
        _call: &<T as frame_system::Config>::RuntimeCall,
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
        if !pq_authorization::with(|authorized| *authorized)
            .unwrap_or_default()
            .is_pq()
        {
            if crate::EcFrozen::<T>::get() {
                return Err(InvalidTransaction::Call.into());
            }
            if crate::PqKeyOf::<T>::contains_key(account)
                || crate::PqCommitmentOf::<T>::contains_key(account)
            {
                return Err(InvalidTransaction::BadSigner.into());
            }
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
