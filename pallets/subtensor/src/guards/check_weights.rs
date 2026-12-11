use super::{CallOf, DispatchableOriginOf, applicable_call};
use crate::weights::WeightInfo;
use crate::{Call, Config, Error, Pallet, TotalNetworks, WeightCommits};
use frame_support::{
    dispatch::{DispatchErrorWithPostInfo, DispatchExtension, DispatchInfo, PostDispatchInfo},
    pallet_prelude::*,
    traits::{IsSubType, OriginTrait},
};
use sp_core::H256;
use sp_runtime::traits::Dispatchable;
use sp_std::{
    collections::{btree_set::BTreeSet, vec_deque::VecDeque},
    marker::PhantomData,
    vec::Vec,
};
use subtensor_runtime_common::{MechId, NetUid, NetUidStorageIndex};

type WeightCommitQueue = VecDeque<(H256, u64, u64, u64)>;

/// Dispatch extension for weight-setting preconditions.
///
/// Signed weight calls are checked for batch shape, min stake, and commit/reveal
/// prerequisites before dispatch; unrelated calls and non-signed origins pass through.
pub struct CheckWeights<T: Config>(PhantomData<T>);

impl<T: Config> CheckWeights<T> {
    pub(crate) fn applies_to(call: &Call<T>) -> bool {
        matches!(
            call,
            Call::batch_commit_weights { .. }
                | Call::batch_reveal_weights { .. }
                | Call::batch_set_weights { .. }
                | Call::commit_weights { .. }
                | Call::commit_mechanism_weights { .. }
                | Call::reveal_weights { .. }
                | Call::reveal_mechanism_weights { .. }
                | Call::set_weights { .. }
                | Call::set_mechanism_weights { .. }
                | Call::commit_timelocked_weights { .. }
                | Call::commit_timelocked_mechanism_weights { .. }
                | Call::commit_crv3_mechanism_weights { .. }
                | Call::set_mechanism_weights_for { .. }
                | Call::commit_mechanism_weights_for { .. }
                | Call::reveal_mechanism_weights_for { .. }
                | Call::commit_timelocked_mechanism_weights_for { .. }
        )
    }

    pub fn check(who: &T::AccountId, call: &Call<T>) -> Result<(), Error<T>> {
        if let Some((netuid, mecid, hotkey)) = Self::delegated_target(call) {
            Pallet::<T>::check_mech_weight_delegate(who, netuid, mecid, hotkey)?;
        }
        Self::check_input_lengths(call)?;
        Self::check_batch_size(call)?;
        Self::check_min_stake(who, call)?;
        Self::check_null_weight_row_limit(call)?;
        Self::check_commit_reveal(who, call)
    }

    fn delegated_target(call: &Call<T>) -> Option<(NetUid, MechId, &T::AccountId)> {
        match call {
            Call::set_mechanism_weights_for {
                netuid,
                mecid,
                hotkey,
                ..
            }
            | Call::commit_mechanism_weights_for {
                netuid,
                mecid,
                hotkey,
                ..
            }
            | Call::reveal_mechanism_weights_for {
                netuid,
                mecid,
                hotkey,
                ..
            }
            | Call::commit_timelocked_mechanism_weights_for {
                netuid,
                mecid,
                hotkey,
                ..
            } => Some((*netuid, *mecid, hotkey)),
            _ => None,
        }
    }

    fn check_input_lengths(call: &Call<T>) -> Result<(), Error<T>> {
        if let Call::set_weights {
            dests: uids,
            weights: values,
            ..
        }
        | Call::set_mechanism_weights {
            dests: uids,
            weights: values,
            ..
        }
        | Call::reveal_weights { uids, values, .. }
        | Call::reveal_mechanism_weights { uids, values, .. } = call
        {
            ensure!(
                Pallet::<T>::uids_match_values(uids, values),
                Error::<T>::WeightVecNotEqualSize
            );
            return Ok(());
        }

        let lengths_match = match call {
            Call::batch_commit_weights {
                netuids,
                commit_hashes,
            } => netuids.len() == commit_hashes.len(),
            Call::batch_reveal_weights {
                uids_list,
                values_list,
                salts_list,
                version_keys,
                ..
            } => {
                uids_list.len() == values_list.len()
                    && uids_list.len() == salts_list.len()
                    && uids_list.len() == version_keys.len()
            }
            Call::batch_set_weights {
                netuids,
                weights,
                version_keys,
            } => netuids.len() == weights.len() && netuids.len() == version_keys.len(),
            _ => true,
        };

        ensure!(lengths_match, Error::<T>::InputLengthsUnequal);
        if let Call::batch_reveal_weights {
            uids_list,
            values_list,
            ..
        } = call
        {
            for (uids, values) in uids_list.iter().zip(values_list) {
                ensure!(
                    Pallet::<T>::uids_match_values(uids, values),
                    Error::<T>::WeightVecNotEqualSize
                );
            }
        }
        Ok(())
    }

    /// A per-subnet batch must carry at least one item and no more items than there are
    /// networks. These calls are `Pays::No`, so an empty or oversized batch that is admitted
    /// to a block is free block space for the sender.
    fn check_batch_size(call: &Call<T>) -> Result<(), Error<T>> {
        let items = match call {
            Call::batch_commit_weights { netuids, .. }
            | Call::batch_set_weights { netuids, .. } => netuids.len(),
            Call::batch_reveal_weights { uids_list, .. } => uids_list.len(),
            _ => return Ok(()),
        };

        if items == 0 || items > usize::from(TotalNetworks::<T>::get()) {
            return Err(Error::<T>::InvalidBatchLength);
        }
        Ok(())
    }

    fn ensure_min_stake(who: &T::AccountId, netuid: NetUid) -> Result<(), Error<T>> {
        ensure!(!netuid.is_root(), Error::<T>::CanNotSetRootNetworkWeights);
        let uid = Pallet::<T>::get_uid_for_net_and_hotkey(netuid, who)
            .map_err(|_| Error::<T>::HotKeyNotRegisteredInSubNet)?;
        if Pallet::<T>::get_epoch_consensus(netuid) == crate::EpochConsensus::Null
            && !Pallet::<T>::get_validator_permit_for_uid(netuid, uid)
        {
            return Err(Error::<T>::NeuronNoValidatorPermit);
        }
        if Pallet::<T>::check_weights_min_stake(who, netuid) {
            Ok(())
        } else {
            Err(Error::<T>::NotEnoughStakeToSetWeights)
        }
    }

    fn check_min_stake(who: &T::AccountId, call: &Call<T>) -> Result<(), Error<T>> {
        match call {
            Call::commit_weights { netuid, .. }
            | Call::reveal_weights { netuid, .. }
            | Call::batch_reveal_weights { netuid, .. }
            | Call::set_weights { netuid, .. }
            | Call::commit_timelocked_weights { netuid, .. } => {
                Self::ensure_min_stake(who, *netuid)
            }
            Call::commit_mechanism_weights { netuid, mecid, .. }
            | Call::reveal_mechanism_weights { netuid, mecid, .. }
            | Call::set_mechanism_weights { netuid, mecid, .. }
            | Call::commit_timelocked_mechanism_weights { netuid, mecid, .. }
            | Call::commit_crv3_mechanism_weights { netuid, mecid, .. } => {
                Self::ensure_min_stake(who, *netuid)?;
                Pallet::<T>::ensure_mechanism_exists(*netuid, *mecid)
                    .map_err(|_| Error::<T>::MechanismDoesNotExist)
            }
            Call::set_mechanism_weights_for { netuid, hotkey, .. }
            | Call::commit_mechanism_weights_for { netuid, hotkey, .. }
            | Call::reveal_mechanism_weights_for { netuid, hotkey, .. }
            | Call::commit_timelocked_mechanism_weights_for { netuid, hotkey, .. } => {
                Self::ensure_min_stake(hotkey, *netuid)
            }
            Call::batch_commit_weights { netuids, .. }
            | Call::batch_set_weights { netuids, .. } => {
                let mut seen = BTreeSet::new();
                for netuid in netuids.iter() {
                    let netuid: NetUid = (*netuid).into();
                    ensure!(seen.insert(netuid), Error::<T>::InvalidValue);
                    Self::ensure_min_stake(who, netuid)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn check_null_weight_row_limit(call: &Call<T>) -> Result<(), Error<T>> {
        match call {
            Call::set_weights {
                netuid,
                dests: uids,
                ..
            }
            | Call::set_mechanism_weights {
                netuid,
                dests: uids,
                ..
            }
            | Call::reveal_weights { netuid, uids, .. }
            | Call::reveal_mechanism_weights { netuid, uids, .. } => {
                ensure!(
                    Pallet::<T>::check_len_uids_within_allowed(*netuid, uids),
                    Error::<T>::UidsLengthExceedUidsInSubNet
                );
                Pallet::<T>::ensure_null_weight_row_limit(*netuid, uids.len())?;
            }
            Call::set_mechanism_weights_for {
                netuid,
                dests: uids,
                ..
            }
            | Call::reveal_mechanism_weights_for { netuid, uids, .. } => {
                Pallet::<T>::ensure_null_weight_row_limit(*netuid, uids.len())?;
            }
            Call::batch_set_weights {
                netuids, weights, ..
            } => {
                for (netuid, row) in netuids.iter().zip(weights) {
                    let netuid: NetUid = (*netuid).into();
                    ensure!(
                        row.len() <= usize::from(Pallet::<T>::get_subnetwork_n(netuid)),
                        Error::<T>::UidsLengthExceedUidsInSubNet
                    );
                    Pallet::<T>::ensure_null_weight_row_limit(netuid, row.len())?;
                }
            }
            Call::batch_reveal_weights {
                netuid, uids_list, ..
            } => {
                for uids in uids_list {
                    ensure!(
                        Pallet::<T>::check_len_uids_within_allowed(*netuid, uids),
                        Error::<T>::UidsLengthExceedUidsInSubNet
                    );
                    Pallet::<T>::ensure_null_weight_row_limit(*netuid, uids.len())?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn find_commit_epoch(commits: &WeightCommitQueue, hash: H256) -> Option<u64> {
        commits
            .iter()
            .find_map(|(commit_hash, commit_epoch, _, _)| {
                (*commit_hash == hash).then_some(*commit_epoch)
            })
    }

    fn check_reveal(
        who: &T::AccountId,
        netuid: NetUid,
        netuid_index: NetUidStorageIndex,
        uids: &[u16],
        values: &[u16],
        salt: &[u16],
        version_key: u64,
    ) -> Result<(), Error<T>> {
        let commits =
            WeightCommits::<T>::get(netuid_index, who).ok_or(Error::<T>::NoWeightsCommitFound)?;
        let hash = Pallet::<T>::get_commit_hash(who, netuid_index, uids, values, salt, version_key);
        let commit_epoch =
            Self::find_commit_epoch(&commits, hash).ok_or(Error::<T>::NoWeightsCommitFound)?;

        if Pallet::<T>::is_reveal_block_range(netuid, commit_epoch) {
            Ok(())
        } else {
            Err(Error::<T>::RevealTooEarly)
        }
    }

    fn check_batch_reveal(
        who: &T::AccountId,
        netuid: NetUid,
        uids_list: &[Vec<u16>],
        values_list: &[Vec<u16>],
        salts_list: &[Vec<u16>],
        version_keys: &[u64],
    ) -> Result<(), Error<T>> {
        if uids_list.len() != values_list.len()
            || uids_list.len() != salts_list.len()
            || uids_list.len() != version_keys.len()
        {
            return Err(Error::<T>::InputLengthsUnequal);
        }

        let netuid_index = NetUidStorageIndex::from(netuid);
        let commits =
            WeightCommits::<T>::get(netuid_index, who).ok_or(Error::<T>::NoWeightsCommitFound)?;

        for (((uids, values), salt), version_key) in uids_list
            .iter()
            .zip(values_list)
            .zip(salts_list)
            .zip(version_keys)
        {
            let hash =
                Pallet::<T>::get_commit_hash(who, netuid_index, uids, values, salt, *version_key);
            let commit_epoch =
                Self::find_commit_epoch(&commits, hash).ok_or(Error::<T>::NoWeightsCommitFound)?;

            if !Pallet::<T>::is_reveal_block_range(netuid, commit_epoch) {
                return Err(Error::<T>::RevealTooEarly);
            }
        }

        Ok(())
    }

    fn check_timelocked_commit(
        netuid: NetUid,
        commit_len: usize,
        reveal_round: u64,
        cr_version: u16,
    ) -> Result<(), Error<T>> {
        ensure!(
            reveal_round >= pallet_drand::LastStoredRound::<T>::get(),
            Error::<T>::InvalidRevealRound
        );
        ensure!(
            cr_version == Pallet::<T>::get_commit_reveal_weights_version(),
            Error::<T>::IncorrectCommitRevealVersion
        );
        Pallet::<T>::ensure_timelocked_commit_size(netuid, commit_len)
    }

    fn check_direct_set(
        who: &T::AccountId,
        netuid: NetUid,
        version_key: u64,
        single_uid: Option<u16>,
    ) -> Result<(), Error<T>> {
        ensure!(
            !Pallet::<T>::get_commit_reveal_weights_enabled(netuid),
            Error::<T>::CommitRevealEnabled
        );
        ensure!(
            Pallet::<T>::check_version_key(netuid, version_key),
            Error::<T>::IncorrectWeightVersionKey
        );
        let uid = Pallet::<T>::get_uid_for_net_and_hotkey(netuid, who)
            .map_err(|_| Error::<T>::HotKeyNotRegisteredInSubNet)?;
        ensure!(
            Pallet::<T>::has_set_weights_permit(netuid, uid, single_uid == Some(uid)),
            Error::<T>::NeuronNoValidatorPermit
        );
        Ok(())
    }

    fn check_commit_reveal(who: &T::AccountId, call: &Call<T>) -> Result<(), Error<T>> {
        if let Call::commit_weights { netuid, .. }
        | Call::commit_mechanism_weights { netuid, .. }
        | Call::commit_timelocked_weights { netuid, .. }
        | Call::commit_timelocked_mechanism_weights { netuid, .. }
        | Call::commit_crv3_mechanism_weights { netuid, .. }
        | Call::reveal_weights { netuid, .. }
        | Call::reveal_mechanism_weights { netuid, .. }
        | Call::batch_reveal_weights { netuid, .. } = call
        {
            ensure!(
                Pallet::<T>::get_commit_reveal_weights_enabled(*netuid),
                Error::<T>::CommitRevealDisabled
            );
        }

        match call {
            Call::reveal_weights {
                netuid,
                uids,
                values,
                salt,
                version_key,
            } => Self::check_reveal(
                who,
                *netuid,
                NetUidStorageIndex::from(*netuid),
                uids,
                values,
                salt,
                *version_key,
            ),
            Call::reveal_mechanism_weights_for {
                netuid,
                mecid,
                hotkey,
                uids,
                values,
                salt,
                version_key,
            } => Self::check_reveal(
                hotkey,
                *netuid,
                Pallet::<T>::get_mechanism_storage_index(*netuid, *mecid),
                uids,
                values,
                salt,
                *version_key,
            ),
            Call::reveal_mechanism_weights {
                netuid,
                mecid,
                uids,
                values,
                salt,
                version_key,
            } => Self::check_reveal(
                who,
                *netuid,
                Pallet::<T>::get_mechanism_storage_index(*netuid, *mecid),
                uids,
                values,
                salt,
                *version_key,
            ),
            Call::batch_reveal_weights {
                netuid,
                uids_list,
                values_list,
                salts_list,
                version_keys,
            } => Self::check_batch_reveal(
                who,
                *netuid,
                uids_list,
                values_list,
                salts_list,
                version_keys,
            ),
            Call::batch_commit_weights { netuids, .. } => {
                for netuid in netuids {
                    ensure!(
                        Pallet::<T>::get_commit_reveal_weights_enabled((*netuid).into()),
                        Error::<T>::CommitRevealDisabled
                    );
                }
                Ok(())
            }
            Call::commit_timelocked_weights {
                netuid,
                commit,
                reveal_round,
                commit_reveal_version,
            }
            | Call::commit_timelocked_mechanism_weights {
                netuid,
                commit,
                reveal_round,
                commit_reveal_version,
                ..
            } => Self::check_timelocked_commit(
                *netuid,
                commit.len(),
                *reveal_round,
                *commit_reveal_version,
            ),
            Call::commit_crv3_mechanism_weights {
                netuid,
                commit,
                reveal_round,
                ..
            } => Self::check_timelocked_commit(*netuid, commit.len(), *reveal_round, 4),
            Call::commit_timelocked_mechanism_weights_for { reveal_round, .. }
                if *reveal_round < pallet_drand::LastStoredRound::<T>::get() =>
            {
                Err(Error::<T>::InvalidRevealRound)
            }
            // Plain weight setting always fails at dispatch on a commit-reveal subnet and
            // the call is `Pays::No`; refuse it before it takes block space.
            Call::set_weights {
                netuid,
                dests,
                weights,
                version_key,
            }
            | Call::set_mechanism_weights {
                netuid,
                dests,
                weights,
                version_key,
                ..
            } => Self::check_direct_set(
                who,
                *netuid,
                *version_key,
                (weights.len() == 1)
                    .then(|| dests.first().copied())
                    .flatten(),
            ),
            Call::batch_set_weights {
                netuids,
                weights,
                version_keys,
            } => {
                for ((netuid, row), version_key) in netuids.iter().zip(weights).zip(version_keys) {
                    Self::check_direct_set(
                        who,
                        (*netuid).into(),
                        (*version_key).into(),
                        (row.len() == 1)
                            .then(|| row.first().map(|(u, _)| u.0))
                            .flatten(),
                    )?;
                }
                Ok(())
            }
            Call::set_mechanism_weights_for { netuid, .. }
                if Pallet::<T>::get_commit_reveal_weights_enabled(*netuid) =>
            {
                Err(Error::<T>::CommitRevealEnabled)
            }
            _ => Ok(()),
        }
    }
}

impl<T> DispatchExtension<CallOf<T>> for CheckWeights<T>
where
    T: Config,
    CallOf<T>: Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo> + IsSubType<Call<T>>,
    DispatchableOriginOf<T>: OriginTrait<AccountId = T::AccountId>,
{
    type Pre = ();

    fn weight(call: &CallOf<T>) -> Weight {
        applicable_call(call, Self::applies_to)
            .map(|call| {
                let items = match call {
                    Call::batch_set_weights { netuids, .. }
                    | Call::batch_commit_weights { netuids, .. } => netuids.len().max(1) as u64,
                    Call::batch_reveal_weights { uids_list, .. } => uids_list.len().max(1) as u64,
                    _ => 1,
                };
                let base =
                    <T as Config>::WeightInfo::check_weights_extension().saturating_mul(items);
                if Self::delegated_target(call).is_some() {
                    base.saturating_add(T::DbWeight::get().reads(7))
                        .saturating_add(Pallet::<T>::hotkey_owner_policy_weight())
                } else {
                    base
                }
            })
            .unwrap_or(Weight::zero())
    }

    fn pre_dispatch(
        origin: &DispatchableOriginOf<T>,
        call: &CallOf<T>,
    ) -> Result<Self::Pre, DispatchErrorWithPostInfo> {
        let Some(who) = origin.as_signer() else {
            return Ok(());
        };

        let Some(call) = applicable_call(call, Self::applies_to) else {
            return Ok(());
        };

        Self::check(who, call).map_err(Into::into)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::CheckWeights;
    use crate::{Error, MAX_CRV3_COMMIT_SIZE_BYTES, tests::mock::*, weights::WeightInfo as _};
    use codec::Compact;
    use frame_support::{
        BoundedVec, assert_ok,
        dispatch::{DispatchExtension, DispatchResultWithPostInfo},
        traits::ConstU32,
        traits::ExtendedDispatchable,
        weights::Weight,
    };
    use frame_system::Call as SystemCall;
    use pallet_drand::LastStoredRound;
    use sp_core::{H256, U256};
    use sp_runtime::DispatchError;
    use subtensor_runtime_common::{MechId, NetUid};

    fn dispatch_with_ext(call: RuntimeCall, origin: RuntimeOrigin) -> DispatchResultWithPostInfo {
        <CheckWeights<Test> as ExtendedDispatchable<RuntimeCall>>::dispatch_with_extension(
            origin, call,
        )
    }

    fn err(result: DispatchResultWithPostInfo) -> DispatchError {
        result.err().unwrap().error
    }

    fn register_neuron(netuid: NetUid, hotkey: U256, coldkey: U256) {
        add_network(netuid, 1, 0);
        setup_reserves(netuid, DEFAULT_RESERVE.into(), DEFAULT_RESERVE.into());
        register_ok_neuron(netuid, hotkey, coldkey, 0);
    }

    fn set_weights_call(netuid: NetUid, uid: u16) -> RuntimeCall {
        RuntimeCall::SubtensorModule(SubtensorCall::set_weights {
            netuid,
            dests: vec![uid],
            weights: vec![1],
            version_key: 0,
        })
    }

    fn reveal_weights_call(netuid: NetUid) -> RuntimeCall {
        RuntimeCall::SubtensorModule(SubtensorCall::reveal_weights {
            netuid,
            uids: vec![0],
            values: vec![1],
            salt: vec![1],
            version_key: 0,
        })
    }

    fn reveal_mechanism_weights_call(netuid: NetUid, mecid: MechId) -> RuntimeCall {
        RuntimeCall::SubtensorModule(SubtensorCall::reveal_mechanism_weights {
            netuid,
            mecid,
            uids: vec![0],
            values: vec![1],
            salt: vec![1],
            version_key: 0,
        })
    }

    fn add_stake_call() -> RuntimeCall {
        RuntimeCall::SubtensorModule(SubtensorCall::add_stake {
            hotkey: U256::from(1),
            netuid: 1u16.into(),
            amount_staked: 1_000u64.into(),
        })
    }

    fn checked_weight_calls(netuid: NetUid) -> Vec<RuntimeCall> {
        let bounded_commit =
            BoundedVec::<u8, ConstU32<MAX_CRV3_COMMIT_SIZE_BYTES>>::try_from(vec![0]).unwrap();

        vec![
            set_weights_call(netuid, 0),
            RuntimeCall::SubtensorModule(SubtensorCall::set_mechanism_weights {
                netuid,
                mecid: MechId::MAIN,
                dests: vec![0],
                weights: vec![1],
                version_key: 0,
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::batch_set_weights {
                netuids: vec![Compact(netuid)],
                weights: vec![vec![(Compact(0_u16), Compact(1_u16))]],
                version_keys: vec![Compact(0_u64)],
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::commit_weights {
                netuid,
                commit_hash: H256::zero(),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::commit_mechanism_weights {
                netuid,
                mecid: MechId::MAIN,
                commit_hash: H256::zero(),
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::batch_commit_weights {
                netuids: vec![Compact(netuid)],
                commit_hashes: vec![H256::zero()],
            }),
            reveal_weights_call(netuid),
            reveal_mechanism_weights_call(netuid, MechId::MAIN),
            RuntimeCall::SubtensorModule(SubtensorCall::batch_reveal_weights {
                netuid,
                uids_list: vec![vec![0]],
                values_list: vec![vec![1]],
                salts_list: vec![vec![1]],
                version_keys: vec![0],
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::commit_timelocked_weights {
                netuid,
                commit: bounded_commit.clone(),
                reveal_round: 0,
                commit_reveal_version: 0,
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::commit_timelocked_mechanism_weights {
                netuid,
                mecid: MechId::MAIN,
                commit: bounded_commit.clone(),
                reveal_round: 0,
                commit_reveal_version: 0,
            }),
            RuntimeCall::SubtensorModule(SubtensorCall::commit_crv3_mechanism_weights {
                netuid,
                mecid: MechId::MAIN,
                commit: bounded_commit,
                reveal_round: 0,
            }),
        ]
    }

    #[test]
    fn weight_only_charges_weight_related_calls() {
        let netuid = NetUid::from(1);
        let expected = <Test as crate::Config>::WeightInfo::check_weights_extension();

        for call in [
            RuntimeCall::System(SystemCall::remark { remark: vec![] }),
            add_stake_call(),
        ] {
            assert_eq!(
                <CheckWeights<Test> as DispatchExtension<RuntimeCall>>::weight(&call),
                Weight::zero()
            );
        }

        for call in checked_weight_calls(netuid) {
            assert_eq!(
                <CheckWeights<Test> as DispatchExtension<RuntimeCall>>::weight(&call),
                expected
            );
        }
    }

    #[test]
    fn unrelated_calls_pass_through() {
        new_test_ext(0).execute_with(|| {
            let call = RuntimeCall::System(SystemCall::remark { remark: vec![] });

            assert_ok!(dispatch_with_ext(
                call,
                RuntimeOrigin::signed(U256::from(1))
            ));
        });
    }

    #[test]
    fn mismatched_batch_lengths_are_blocked() {
        new_test_ext(0).execute_with(|| {
            let netuid = NetUid::from(1);
            let hotkey = U256::from(1);
            let calls = [
                RuntimeCall::SubtensorModule(SubtensorCall::batch_commit_weights {
                    netuids: vec![Compact(netuid)],
                    commit_hashes: vec![],
                }),
                RuntimeCall::SubtensorModule(SubtensorCall::batch_reveal_weights {
                    netuid,
                    uids_list: vec![vec![0]],
                    values_list: vec![],
                    salts_list: vec![vec![1]],
                    version_keys: vec![0],
                }),
                RuntimeCall::SubtensorModule(SubtensorCall::batch_set_weights {
                    netuids: vec![Compact(netuid)],
                    weights: vec![],
                    version_keys: vec![Compact(0_u64)],
                }),
            ];

            for call in calls {
                assert_eq!(
                    err(dispatch_with_ext(call, RuntimeOrigin::signed(hotkey))),
                    Error::<Test>::InputLengthsUnequal.into()
                );
            }
        });
    }

    #[test]
    fn low_stake_weight_calls_are_blocked() {
        new_test_ext(0).execute_with(|| {
            let netuid = NetUid::from(1);
            let hotkey = U256::from(1);
            let coldkey = U256::from(2);
            add_network_disable_commit_reveal(netuid, 1, 0);
            setup_reserves(netuid, DEFAULT_RESERVE.into(), DEFAULT_RESERVE.into());
            SubtensorModule::append_neuron(netuid, &hotkey, 0);
            crate::Owner::<Test>::insert(hotkey, coldkey);
            SubtensorModule::set_stake_threshold(1_000_000_000_000_u64);

            for call in checked_weight_calls(netuid) {
                assert_eq!(
                    err(dispatch_with_ext(call, RuntimeOrigin::signed(hotkey))),
                    Error::<Test>::NotEnoughStakeToSetWeights.into()
                );
            }
        });
    }

    #[test]
    fn valid_set_weights_call_dispatches() {
        new_test_ext(0).execute_with(|| {
            let netuid = NetUid::from(1);
            let hotkey = U256::from(1);
            let coldkey = U256::from(2);
            add_network_disable_commit_reveal(netuid, 1, 0);
            setup_reserves(netuid, DEFAULT_RESERVE.into(), DEFAULT_RESERVE.into());
            register_ok_neuron(netuid, hotkey, coldkey, 0);
            SubtensorModule::set_stake_threshold(0);
            let uid = SubtensorModule::get_uid_for_net_and_hotkey(netuid, &hotkey).unwrap();

            assert_ok!(dispatch_with_ext(
                set_weights_call(netuid, uid),
                RuntimeOrigin::signed(hotkey)
            ));
        });
    }

    #[test]
    fn missing_commit_is_blocked() {
        new_test_ext(0).execute_with(|| {
            let netuid = NetUid::from(1);
            let hotkey = U256::from(1);
            let coldkey = U256::from(2);
            register_neuron(netuid, hotkey, coldkey);
            SubtensorModule::set_stake_threshold(0);
            let calls = [
                reveal_weights_call(netuid),
                reveal_mechanism_weights_call(netuid, MechId::MAIN),
                RuntimeCall::SubtensorModule(SubtensorCall::batch_reveal_weights {
                    netuid,
                    uids_list: vec![vec![0]],
                    values_list: vec![vec![1]],
                    salts_list: vec![vec![1]],
                    version_keys: vec![0],
                }),
            ];

            for call in calls {
                assert_eq!(
                    err(dispatch_with_ext(call, RuntimeOrigin::signed(hotkey))),
                    Error::<Test>::NoWeightsCommitFound.into()
                );
            }
        });
    }

    #[test]
    fn reveal_before_window_is_blocked() {
        new_test_ext(0).execute_with(|| {
            let netuid = NetUid::from(1);
            let hotkey = U256::from(1);
            let coldkey = U256::from(2);
            let uids = vec![0];
            let values = vec![1];
            let salt = vec![1];
            let version_key = 0;
            register_neuron(netuid, hotkey, coldkey);
            SubtensorModule::set_commit_reveal_weights_enabled(netuid, true);
            SubtensorModule::set_stake_threshold(0);
            let commit_hash = SubtensorModule::get_commit_hash(
                &hotkey,
                netuid.into(),
                &uids,
                &values,
                &salt,
                version_key,
            );
            assert_ok!(SubtensorModule::commit_weights(
                RuntimeOrigin::signed(hotkey),
                netuid,
                commit_hash,
            ));

            assert_eq!(
                err(dispatch_with_ext(
                    reveal_weights_call(netuid),
                    RuntimeOrigin::signed(hotkey)
                )),
                Error::<Test>::RevealTooEarly.into()
            );
        });
    }

    #[test]
    fn valid_mechanism_reveal_dispatches() {
        for (mecid, mechanism_count) in [
            (MechId::MAIN, None),
            (MechId::from(1_u8), Some(MechId::from(2_u8))),
        ] {
            new_test_ext(0).execute_with(|| {
                let netuid = NetUid::from(1);
                let hotkey = U256::from(1);
                let coldkey = U256::from(2);
                let uids = vec![0];
                let values = vec![1];
                let salt = vec![1];
                let version_key = 0;
                register_neuron(netuid, hotkey, coldkey);
                if let Some(mechanism_count) = mechanism_count {
                    crate::MechanismCountCurrent::<Test>::insert(netuid, mechanism_count);
                }
                SubtensorModule::set_commit_reveal_weights_enabled(netuid, true);
                SubtensorModule::set_stake_threshold(0);

                let commit_hash = SubtensorModule::get_commit_hash(
                    &hotkey,
                    SubtensorModule::get_mechanism_storage_index(netuid, mecid),
                    &uids,
                    &values,
                    &salt,
                    version_key,
                );
                assert_ok!(SubtensorModule::commit_mechanism_weights(
                    RuntimeOrigin::signed(hotkey),
                    netuid,
                    mecid,
                    commit_hash,
                ));
                step_epochs(1, netuid);

                let call = RuntimeCall::SubtensorModule(SubtensorCall::reveal_mechanism_weights {
                    netuid,
                    mecid,
                    uids,
                    values,
                    salt,
                    version_key,
                });
                assert_ok!(dispatch_with_ext(call, RuntimeOrigin::signed(hotkey)));
            });
        }
    }

    #[test]
    fn invalid_reveal_round_is_blocked() {
        new_test_ext(0).execute_with(|| {
            LastStoredRound::<Test>::put(1_000_u64);
            let netuid = NetUid::from(1);
            let hotkey = U256::from(1);
            let coldkey = U256::from(2);
            register_neuron(netuid, hotkey, coldkey);
            SubtensorModule::set_stake_threshold(0);
            let commit =
                BoundedVec::<u8, ConstU32<MAX_CRV3_COMMIT_SIZE_BYTES>>::try_from(vec![0]).unwrap();
            let calls = [
                RuntimeCall::SubtensorModule(SubtensorCall::commit_timelocked_weights {
                    netuid,
                    commit: commit.clone(),
                    reveal_round: 999,
                    commit_reveal_version: 0,
                }),
                RuntimeCall::SubtensorModule(SubtensorCall::commit_timelocked_mechanism_weights {
                    netuid,
                    mecid: MechId::MAIN,
                    commit: commit.clone(),
                    reveal_round: 999,
                    commit_reveal_version: 0,
                }),
                RuntimeCall::SubtensorModule(SubtensorCall::commit_crv3_mechanism_weights {
                    netuid,
                    mecid: MechId::MAIN,
                    commit,
                    reveal_round: 999,
                }),
            ];

            for call in calls {
                assert_eq!(
                    err(dispatch_with_ext(call, RuntimeOrigin::signed(hotkey))),
                    Error::<Test>::InvalidRevealRound.into()
                );
            }
        });
    }

    #[test]
    fn delegated_weight_calls_require_authorized_delegate() {
        use crate::SubtensorTransactionExtension as Ext;
        use sp_runtime::{
            traits::{TransactionExtension, TxBaseImplication},
            transaction_validity::{InvalidTransaction, TransactionSource},
        };
        use subtensor_runtime_common::CustomTransactionError;

        let run = |who, c: &RuntimeCall| dispatch_with_ext(c.clone(), RuntimeOrigin::signed(who));
        let validate = |who, c: &RuntimeCall| {
            Ext::<Test>::new()
                .validate(
                    RuntimeOrigin::signed(who),
                    c,
                    &Default::default(),
                    0,
                    (),
                    &TxBaseImplication(()),
                    TransactionSource::External,
                )
                .map(|(v, _, _)| v)
        };

        new_test_ext(1).execute_with(|| {
            let (netuid, mecid) = (NetUid::from(1), MechId::MAIN);
            let (hotkey, coldkey, delegate, attacker) =
                (U256::from(1), U256::from(2), U256::from(3), U256::from(4));
            register_neuron(netuid, hotkey, coldkey);
            SubtensorModule::set_commit_reveal_weights_enabled(netuid, false);
            SubtensorModule::set_stake_threshold(0);
            SubtensorModule::set_weights_set_rate_limit(netuid, 10);
            assert_ok!(SubtensorModule::set_mech_weight_delegate(
                RuntimeOrigin::signed(hotkey),
                netuid,
                mecid,
                Some(delegate),
            ));
            run_to_block(12);

            let idx = SubtensorModule::get_mechanism_storage_index(netuid, mecid);
            let commit_hash = SubtensorModule::get_commit_hash(&hotkey, idx, &[0], &[1], &[1], 0);
            let commit =
                BoundedVec::<u8, ConstU32<MAX_CRV3_COMMIT_SIZE_BYTES>>::try_from(vec![0]).unwrap();
            let calls: [RuntimeCall; 4] = [
                SubtensorCall::set_mechanism_weights_for {
                    netuid,
                    mecid,
                    hotkey,
                    dests: vec![0],
                    weights: vec![1],
                    version_key: 0,
                }
                .into(),
                SubtensorCall::commit_mechanism_weights_for {
                    netuid,
                    mecid,
                    hotkey,
                    commit_hash,
                }
                .into(),
                SubtensorCall::commit_timelocked_mechanism_weights_for {
                    netuid,
                    mecid,
                    hotkey,
                    commit,
                    reveal_round: 1,
                    commit_reveal_version: 0,
                }
                .into(),
                SubtensorCall::reveal_mechanism_weights_for {
                    netuid,
                    mecid,
                    hotkey,
                    uids: vec![0],
                    values: vec![1],
                    salt: vec![1],
                    version_key: 0,
                }
                .into(),
            ];

            let bad =
                Err(InvalidTransaction::Custom(CustomTransactionError::BadRequest.into()).into());
            for call in &calls {
                assert_eq!(
                    err(run(attacker, call)),
                    Error::<Test>::NotMechWeightDelegate.into()
                );
                assert_eq!(validate(attacker, call), bad);
            }
            assert_ok!(validate(delegate, &calls[0]));
            let provides = validate(delegate, &calls[1]).unwrap().provides;
            assert!(!provides.is_empty());
            assert_eq!(validate(delegate, &calls[2]).unwrap().provides, provides);

            SubtensorModule::set_commit_reveal_weights_enabled(netuid, true);
            assert_ok!(run(delegate, &calls[1]));
            step_epochs(1, netuid);
            assert_eq!(validate(attacker, &calls[3]), bad);
            assert_ok!(validate(delegate, &calls[3]));
            assert_ok!(run(delegate, &calls[3]));
        });
    }

    #[test]
    fn guard_rejects_malformed_weight_commit_reveal_and_batch_calls() {
        use Error as E;
        new_test_ext(0).execute_with(|| {
            let (root, sn1, sn2) = (NetUid::ROOT, NetUid::from(1), NetUid::from(2));
            let (hk, ck) = (U256::from(1), U256::from(2));
            register_neuron(sn1, hk, ck);
            register_ok_neuron(sn1, U256::from(3), U256::from(4), 0);
            register_neuron(sn2, hk, ck);
            SubtensorModule::set_stake_threshold(0);
            let other = SubtensorModule::get_uid_for_net_and_hotkey(sn1, &U256::from(3)).unwrap();
            let mk = |n| {
                BoundedVec::<u8, ConstU32<MAX_CRV3_COMMIT_SIZE_BYTES>>::try_from(vec![0u8; n])
                    .unwrap()
            };
            let (sm, big) = (mk(1), mk(crate::YUMA_COMMIT_SIZE_BYTES as usize + 1));
            let row = |n| vec![(Compact(0u16), Compact(1u16)); n];
            let chk = |c, e: E<Test>| assert_eq!(CheckWeights::<Test>::check(&hk, &c), Err(e));
            let set = |netuid, d: &[u16], w: &[u16], version_key| SubtensorCall::set_weights {
                netuid,
                dests: d.to_vec(),
                weights: w.to_vec(),
                version_key,
            };
            let tl =
                |netuid, commit, commit_reveal_version| SubtensorCall::commit_timelocked_weights {
                    netuid,
                    commit,
                    reveal_round: 1,
                    commit_reveal_version,
                };
            let rev = |netuid, u: &[u16], v: &[u16]| SubtensorCall::reveal_weights {
                netuid,
                uids: u.to_vec(),
                values: v.to_vec(),
                salt: vec![1],
                version_key: 0,
            };
            let bset = |ns: &[NetUid], weights| SubtensorCall::batch_set_weights {
                netuids: ns.iter().map(|n| Compact(*n)).collect(),
                weights,
                version_keys: vec![Compact(0); ns.len()],
            };
            let bcom = |ns: &[NetUid]| SubtensorCall::batch_commit_weights {
                netuids: ns.iter().map(|n| Compact(*n)).collect(),
                commit_hashes: vec![H256::zero(); ns.len()],
            };

            chk(
                SubtensorCall::commit_weights {
                    netuid: root,
                    commit_hash: H256::zero(),
                },
                E::CanNotSetRootNetworkWeights,
            );
            chk(tl(root, sm.clone(), 4), E::CanNotSetRootNetworkWeights);
            chk(tl(sn1, sm.clone(), 99), E::IncorrectCommitRevealVersion);
            chk(tl(sn1, big.clone(), 4), E::CommitPayloadTooLarge);
            chk(
                SubtensorCall::commit_crv3_mechanism_weights {
                    netuid: sn1,
                    mecid: MechId::MAIN,
                    commit: big,
                    reveal_round: 1,
                },
                E::CommitPayloadTooLarge,
            );
            let bad_mecid = MechId::from(1);
            for c in [
                SubtensorCall::set_mechanism_weights {
                    netuid: sn1,
                    mecid: bad_mecid,
                    dests: vec![0],
                    weights: vec![1],
                    version_key: 0,
                },
                SubtensorCall::commit_mechanism_weights {
                    netuid: sn1,
                    mecid: bad_mecid,
                    commit_hash: H256::zero(),
                },
                SubtensorCall::reveal_mechanism_weights {
                    netuid: sn1,
                    mecid: bad_mecid,
                    uids: vec![0],
                    values: vec![1],
                    salt: vec![1],
                    version_key: 0,
                },
                SubtensorCall::commit_timelocked_mechanism_weights {
                    netuid: sn1,
                    mecid: bad_mecid,
                    commit: sm.clone(),
                    reveal_round: 1,
                    commit_reveal_version: 4,
                },
                SubtensorCall::commit_crv3_mechanism_weights {
                    netuid: sn1,
                    mecid: bad_mecid,
                    commit: sm.clone(),
                    reveal_round: 1,
                },
            ] {
                chk(c, E::MechanismDoesNotExist);
            }
            chk(rev(sn1, &[0, 1], &[1]), E::WeightVecNotEqualSize);
            chk(rev(sn2, &[0, 1], &[1, 1]), E::UidsLengthExceedUidsInSubNet);
            chk(
                bset(&[root, sn1], vec![row(1), row(1)]),
                E::CanNotSetRootNetworkWeights,
            );
            chk(bcom(&[root]), E::CanNotSetRootNetworkWeights);
            chk(bset(&[sn1, sn1], vec![row(1), row(1)]), E::InvalidValue);
            chk(bcom(&[sn1, sn1]), E::InvalidValue);
            chk(bset(&[sn2], vec![row(2)]), E::UidsLengthExceedUidsInSubNet);
            chk(bset(&[sn1], vec![row(1)]), E::CommitRevealEnabled);

            SubtensorModule::set_commit_reveal_weights_enabled(sn1, false);
            chk(
                SubtensorCall::commit_weights {
                    netuid: sn1,
                    commit_hash: H256::zero(),
                },
                E::CommitRevealDisabled,
            );
            chk(bcom(&[sn1]), E::CommitRevealDisabled);
            chk(tl(sn1, sm, 4), E::CommitRevealDisabled);
            chk(rev(sn1, &[0], &[1]), E::CommitRevealDisabled);
            chk(
                SubtensorCall::batch_reveal_weights {
                    netuid: sn1,
                    uids_list: vec![vec![0]],
                    values_list: vec![vec![1]],
                    salts_list: vec![vec![1]],
                    version_keys: vec![0],
                },
                E::CommitRevealDisabled,
            );
            chk(set(root, &[0], &[1], 0), E::CanNotSetRootNetworkWeights);
            chk(set(sn1, &[0, 1], &[1], 0), E::WeightVecNotEqualSize);
            chk(
                set(sn1, &[0, 1, 2], &[1, 1, 1], 0),
                E::UidsLengthExceedUidsInSubNet,
            );
            chk(set(sn1, &[other], &[1], 0), E::NeuronNoValidatorPermit);
            crate::WeightsVersionKey::<Test>::insert(sn1, 10);
            chk(set(sn1, &[0], &[1], 9), E::IncorrectWeightVersionKey);

            let w1 = <CheckWeights<Test> as DispatchExtension<RuntimeCall>>::weight(
                &RuntimeCall::SubtensorModule(bset(&[sn1], vec![row(1)])),
            );
            let w3 = <CheckWeights<Test> as DispatchExtension<RuntimeCall>>::weight(
                &RuntimeCall::SubtensorModule(bset(&[sn1, sn2, sn1], vec![row(1); 3])),
            );
            assert_eq!(w3, w1.saturating_mul(3));
        });
    }
}
