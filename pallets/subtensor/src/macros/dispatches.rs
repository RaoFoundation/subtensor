#![allow(clippy::crate_in_macro_def)]
use frame_support::pallet_macros::pallet_section;

/// A [`pallet_section`] that defines the errors for a pallet.
/// This can later be imported into the pallet using [`import_section`].
#[pallet_section]
mod dispatches {
    use frame_support::pallet_prelude::DispatchResultWithPostInfo;
    use frame_support::traits::{Get, schedule::v3::Anon as ScheduleAnon};
    use frame_system::pallet_prelude::BlockNumberFor;
    use sp_core::ecdsa::Signature;
    use sp_runtime::{Percent, Saturating, traits::Hash};

    use crate::MAX_BASKET_SWAP_LEGS;
    use crate::MAX_CRV3_COMMIT_SIZE_BYTES;
    use crate::MAX_ROOT_CLAIM_THRESHOLD;
    use crate::swap::swap_coldkey::ColdkeySwapPolicyImportMode;
    /// Dispatchable functions allow users to interact with the pallet and invoke state changes.
    /// These functions materialize as "extrinsics", which are often compared to transactions.
    /// Dispatchable functions must be annotated with a weight and must return a DispatchResult.
    #[pallet::call]
    impl<T: Config> Pallet<T> {
        #![deny(clippy::expect_used)]

        /// Sets the caller weights for the incentive mechanism. The call can be
        /// made from the hotkey account so is potentially insecure, however, the damage
        /// of changing weights is minimal if caught early. This function includes all the
        /// checks that the passed weights meet the requirements. Stored weights are u16s
        /// max-upscaled by the pallet, so the largest non-zero supplied weight is stored
        /// as `u16::MAX`. The weights determine how inflation propagates outward
        /// from this peer.
        ///
        /// # Note
        /// Input weights are relative. They do not need to sum to a particular
        /// value before submission.
        ///
        /// # Arguments
        /// * `origin`: The caller, a hotkey who wishes to set their weights.
        ///
        /// * `netuid`: The network uid we are setting these weights on.
        ///
        /// * `dests`: The edge endpoint for the weight, i.e. j for w_ij.
        ///
        /// * `weights`: Relative u16-encoded weights, max-upscaled by the pallet before storage.
        ///
        /// * `version_key`: The network version key to check if the validator is up to date.
        ///
        /// # Events
        /// * `WeightsSet`: On successfully setting the weights on chain.
        ///
        /// # Errors
        /// * `MechanismDoesNotExist`: Attempting to set weights on a non-existent network.
        ///
        /// * `NotRegistered`: Attempting to set weights from a non registered account.
        ///
        /// * `WeightVecNotEqualSize`: Attempting to set weights with uids not of same length.
        ///
        /// * `DuplicateUids`: Attempting to set weights with duplicate uids.
        ///
        /// * `UidsLengthExceedUidsInSubNet`: Attempting to set weights above the max allowed uids.
        ///
        /// * `UidVecContainInvalidOne`: Attempting to set weights with invalid uids.
        ///
        /// * `WeightVecLengthIsLow`: Attempting to set weights with fewer weights than min.
        ///
        /// * `MaxWeightExceeded`: Attempting to set weights with max value exceeding limit.
        #[pallet::call_index(0)]
        #[pallet::weight((Pallet::<T>::set_weights_weight(*netuid, dests.len() as u32), DispatchClass::Normal, Pays::No))]
        pub fn set_weights(
            origin: OriginFor<T>,
            netuid: NetUid,
            dests: Vec<u16>,
            weights: Vec<u16>,
            version_key: u64,
        ) -> DispatchResult {
            if Self::get_commit_reveal_weights_enabled(netuid) {
                Err(Error::<T>::CommitRevealEnabled.into())
            } else {
                Self::do_set_weights(origin, netuid, dests, weights, version_key)
            }
        }

        /// Sets the caller weights for the incentive mechanism for mechanisms. The call
        /// can be made from the hotkey account so is potentially insecure, however, the damage
        /// of changing weights is minimal if caught early. This function includes all the
        /// checks that the passed weights meet the requirements. Stored weights are u16s
        /// max-upscaled by the pallet, so the largest non-zero supplied weight is stored
        /// as `u16::MAX`. The weights determine how inflation propagates outward
        /// from this peer.
        ///
        /// # Note
        /// Input weights are relative. They do not need to sum to a particular
        /// value before submission.
        ///
        /// # Arguments
        /// * `origin`: The caller, a hotkey who wishes to set their weights.
        ///
        /// * `netuid`: The network uid we are setting these weights on.
        ///
        /// * `mecid`: The u8 mechnism identifier.
        ///
        /// * `dests`: The edge endpoint for the weight, i.e. j for w_ij.
        ///
        /// * `weights`: Relative u16-encoded weights, max-upscaled by the pallet before storage.
        ///
        /// * `version_key`: The network version key to check if the validator is up to date.
        ///
        /// # Events
        /// * `WeightsSet`: On successfully setting the weights on chain.
        ///
        /// # Errors
        /// * `MechanismDoesNotExist`: Attempting to set weights on a non-existent network.
        ///
        /// * `NotRegistered`: Attempting to set weights from a non registered account.
        ///
        /// * `WeightVecNotEqualSize`: Attempting to set weights with uids not of same length.
        ///
        /// * `DuplicateUids`: Attempting to set weights with duplicate uids.
        ///
        /// * `UidsLengthExceedUidsInSubNet`: Attempting to set weights above the max allowed uids.
        ///
        /// * `UidVecContainInvalidOne`: Attempting to set weights with invalid uids.
        ///
        /// * `WeightVecLengthIsLow`: Attempting to set weights with fewer weights than min.
        ///
        /// * `MaxWeightExceeded`: Attempting to set weights with max value exceeding limit.
        #[pallet::call_index(119)]
        #[pallet::weight((Pallet::<T>::set_mechanism_weights_weight(*netuid, dests.len() as u32), DispatchClass::Normal, Pays::No))]
        pub fn set_mechanism_weights(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            dests: Vec<u16>,
            weights: Vec<u16>,
            version_key: u64,
        ) -> DispatchResult {
            if Self::get_commit_reveal_weights_enabled(netuid) {
                Err(Error::<T>::CommitRevealEnabled.into())
            } else {
                Self::do_set_mechanism_weights(origin, netuid, mecid, dests, weights, version_key)
            }
        }

        /// Allows a hotkey to set weights for multiple netuids as a batch.
        ///
        /// # Arguments
        /// * `origin`: The caller, a hotkey who wishes to set their weights.
        ///
        /// * `netuids`: The network uids we are setting these weights on.
        ///
        /// * `weights`: The weights to set for each network. [(uid, weight), ...].
        ///
        /// * `version_keys`: The network version keys to check if the validator is up to date.
        ///
        /// # Events
        /// * `WeightsSet`: On successfully setting the weights on chain.
        /// * `BatchWeightsCompleted`: On success of the batch.
        /// * `BatchCompletedWithErrors`: On failure of any of the weights in the batch.
        /// * `BatchWeightItemFailed`: On failure for each failed item in the batch.
        ///
        #[pallet::call_index(80)]
        #[pallet::weight((Pallet::<T>::batch_set_weights_weight(netuids, weights), DispatchClass::Normal, Pays::No))]
        pub fn batch_set_weights(
            origin: OriginFor<T>,
            netuids: Vec<Compact<NetUid>>,
            weights: Vec<Vec<(Compact<u16>, Compact<u16>)>>,
            version_keys: Vec<Compact<u64>>,
        ) -> DispatchResult {
            Self::do_batch_set_weights(origin, netuids, weights, version_keys)
        }

        /// Used to commit a hash of your weight values to later be revealed.
        ///
        /// # Arguments
        /// * `origin`: The signature of the committing hotkey.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `commit_hash`: The hash representing the committed weights.
        ///
        /// # Errors
        /// * `CommitRevealDisabled`: Attempting to commit when the commit-reveal mechanism is disabled.
        ///
        /// * `TooManyUnrevealedCommits`: Attempting to commit when the user has more than the allowed limit of unrevealed commits.
        ///
        #[pallet::call_index(96)]
        #[pallet::weight((<T as crate::pallet::Config>::WeightInfo::commit_weights(), DispatchClass::Normal, Pays::No))]
        pub fn commit_weights(
            origin: OriginFor<T>,
            netuid: NetUid,
            commit_hash: H256,
        ) -> DispatchResult {
            Self::do_commit_weights(origin, netuid, commit_hash)
        }

        /// Used to commit a hash of your weight values to later be revealed for mechanisms.
        ///
        /// # Arguments
        /// * `origin`: The signature of the committing hotkey.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `mecid`: The u8 mechanism identifier.
        ///
        /// * `commit_hash`: The hash representing the committed weights.
        ///
        /// # Errors
        /// * `CommitRevealDisabled`: Attempting to commit when the commit-reveal mechanism is disabled.
        ///
        /// * `TooManyUnrevealedCommits`: Attempting to commit when the user has more than the allowed limit of unrevealed commits.
        ///
        #[pallet::call_index(115)]
        #[pallet::weight((<T as Config>::WeightInfo::commit_mechanism_weights(), DispatchClass::Normal, Pays::No))]
        pub fn commit_mechanism_weights(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            commit_hash: H256,
        ) -> DispatchResult {
            Self::do_commit_mechanism_weights(origin, netuid, mecid, commit_hash)
        }

        /// Allows a hotkey to commit weight hashes for multiple netuids as a batch.
        ///
        /// # Arguments
        /// * `origin`: The caller, a hotkey who wishes to set their weights.
        ///
        /// * `netuids`: The network uids we are setting these weights on.
        ///
        /// * `commit_hashes`: The commit hashes to commit.
        ///
        /// # Events
        /// * `WeightsSet`: On successfully setting the weights on chain.
        /// * `BatchWeightsCompleted`: On success of the batch.
        /// * `BatchCompletedWithErrors`: On failure of any of the weights in the batch.
        /// * `BatchWeightItemFailed`: On failure for each failed item in the batch.
        ///
        #[pallet::call_index(100)]
        #[pallet::weight((Pallet::<T>::batch_commit_weights_weight(netuids.len() as u32), DispatchClass::Normal, Pays::No))]
        pub fn batch_commit_weights(
            origin: OriginFor<T>,
            netuids: Vec<Compact<NetUid>>,
            commit_hashes: Vec<H256>,
        ) -> DispatchResult {
            Self::do_batch_commit_weights(origin, netuids, commit_hashes)
        }

        /// Used to reveal the weights for a previously committed hash.
        ///
        /// # Arguments
        /// * `origin`: The signature of the revealing hotkey.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `uids`: The uids for the weights being revealed.
        ///
        /// * `values`: The values of the weights being revealed.
        ///
        /// * `salt`: The salt used to generate the commit hash.
        ///
        /// * `version_key`: The network version key.
        ///
        /// # Errors
        /// * `CommitRevealDisabled`: Attempting to reveal weights when the commit-reveal mechanism is disabled.
        ///
        /// * `NoWeightsCommitFound`: Attempting to reveal weights without an existing commit.
        ///
        /// * `ExpiredWeightCommit`: Attempting to reveal a weight commit that has expired.
        ///
        /// * `RevealTooEarly`: Attempting to reveal weights outside the valid reveal period.
        ///
        /// * `InvalidRevealCommitHashNotMatch`: The revealed hash does not match any committed hash.
        ///
        #[pallet::call_index(97)]
        #[pallet::weight((Pallet::<T>::reveal_weights_weight(*netuid, uids.len() as u32), DispatchClass::Normal, Pays::No))]
        pub fn reveal_weights(
            origin: OriginFor<T>,
            netuid: NetUid,
            uids: Vec<u16>,
            values: Vec<u16>,
            salt: Vec<u16>,
            version_key: u64,
        ) -> DispatchResult {
            Self::do_reveal_weights(origin, netuid, uids, values, salt, version_key)
        }

        /// Used to reveal the weights for a previously committed hash for mechanisms.
        ///
        /// # Arguments
        /// * `origin`: The signature of the revealing hotkey.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `mecid`: The u8 mechanism identifier.
        ///
        /// * `uids`: The uids for the weights being revealed.
        ///
        /// * `values`: The values of the weights being revealed.
        ///
        /// * `salt`: The salt used to generate the commit hash.
        ///
        /// * `version_key`: The network version key.
        ///
        /// # Errors
        /// * `CommitRevealDisabled`: Attempting to reveal weights when the commit-reveal mechanism is disabled.
        ///
        /// * `NoWeightsCommitFound`: Attempting to reveal weights without an existing commit.
        ///
        /// * `ExpiredWeightCommit`: Attempting to reveal a weight commit that has expired.
        ///
        /// * `RevealTooEarly`: Attempting to reveal weights outside the valid reveal period.
        ///
        /// * `InvalidRevealCommitHashNotMatch`: The revealed hash does not match any committed hash.
        ///
        #[pallet::call_index(116)]
        #[pallet::weight((Pallet::<T>::reveal_mechanism_weights_weight(*netuid, uids.len() as u32), DispatchClass::Normal, Pays::No))]
        pub fn reveal_mechanism_weights(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            uids: Vec<u16>,
            values: Vec<u16>,
            salt: Vec<u16>,
            version_key: u64,
        ) -> DispatchResult {
            Self::do_reveal_mechanism_weights(
                origin,
                netuid,
                mecid,
                uids,
                values,
                salt,
                version_key,
            )
        }

        // Used to commit encrypted commit-reveal v3 weight values to later be revealed.
        //
        // # Arguments
        // * `origin`: The committing hotkey.
        //
        // * `netuid`: The u16 network identifier.
        //
        // * `commit`: The encrypted compressed commit.
        //     The steps for this are:
        //     1. Instantiate [`WeightsTlockPayload`]
        //     2. Serialize it using the `parity_scale_codec::Encode` trait
        //     3. Encrypt it following the steps (here)[https://github.com/ideal-lab5/tle/blob/f8e6019f0fb02c380ebfa6b30efb61786dede07b/timelock/src/tlock.rs#L283-L336]
        //        to produce a [`TLECiphertext<TinyBLS381>`] type.
        //     4. Serialize and compress using the `ark-serialize` `CanonicalSerialize` trait.
        //
        // * `reveal_round`: The drand reveal round which will be avaliable during epoch `n+1` from the current
        //      epoch.
        //
        // # Errors
        // * `CommitRevealV3Disabled`: Attempting to commit when the commit-reveal mechanism is disabled.
        //
        // * `TooManyUnrevealedCommits`: Attempting to commit when the user has more than the allowed limit of unrevealed commits.
        //
        // #[pallet::call_index(99)]
        // #[pallet::weight((Weight::from_parts(77_750_000, 0)
        // .saturating_add(T::DbWeight::get().reads(9_u64))
        // .saturating_add(T::DbWeight::get().writes(2)), DispatchClass::Normal, Pays::No))]
        // pub fn commit_crv3_weights(
        //     origin: T::RuntimeOrigin,
        //     netuid: NetUid,
        //     commit: BoundedVec<u8, ConstU32<MAX_CRV3_COMMIT_SIZE_BYTES>>,
        //     reveal_round: u64,
        // ) -> DispatchResult {
        //     Self::do_commit_timelocked_weights(origin, netuid, commit, reveal_round, 4)
        // }

        /// Used to commit encrypted commit-reveal v3 weight values to later be revealed for mechanisms.
        ///
        /// # Arguments
        /// * `origin`: The committing hotkey.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `mecid`: The u8 mechanism identifier.
        ///
        /// * `commit`: The encrypted compressed commit.
        ///     The steps for this are:
        ///     1. Instantiate [`WeightsTlockPayload`]
        ///     2. Serialize it using the `parity_scale_codec::Encode` trait
        ///     3. Encrypt it following the steps (here)[https://github.com/ideal-lab5/tle/blob/f8e6019f0fb02c380ebfa6b30efb61786dede07b/timelock/src/tlock.rs#L283-L336]
        ///        to produce a [`TLECiphertext<TinyBLS381>`] type.
        ///     4. Serialize and compress using the `ark-serialize` `CanonicalSerialize` trait.
        ///
        /// * `reveal_round`: The drand reveal round which will be avaliable during epoch `n+1` from the current
        ///      epoch.
        ///
        /// # Errors
        /// * `CommitRevealV3Disabled`: Attempting to commit when the commit-reveal mechanism is disabled.
        ///
        /// * `TooManyUnrevealedCommits`: Attempting to commit when the user has more than the allowed limit of unrevealed commits.
        ///
        #[pallet::call_index(117)]
        #[pallet::weight((Pallet::<T>::timelock_weight_for_mode(*netuid, <T as Config>::WeightInfo::commit_crv3_mechanism_weights(), <T as Config>::WeightInfo::commit_crv3_mechanism_weights_null()), DispatchClass::Normal, Pays::No))]
        pub fn commit_crv3_mechanism_weights(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            commit: BoundedVec<u8, ConstU32<MAX_CRV3_COMMIT_SIZE_BYTES>>,
            reveal_round: u64,
        ) -> DispatchResult {
            Self::do_commit_timelocked_mechanism_weights(
                origin,
                netuid,
                mecid,
                commit,
                reveal_round,
                4,
            )
        }

        /// The implementation for batch revealing committed weights.
        ///
        /// # Arguments
        /// * `origin`: The signature of the revealing hotkey.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `uids_list`: A list of uids for each set of weights being revealed.
        ///
        /// * `values_list`: A list of values for each set of weights being revealed.
        ///
        /// * `salts_list`: A list of salts used to generate the commit hashes.
        ///
        /// * `version_keys`: A list of network version keys.
        ///
        /// # Errors
        /// * `CommitRevealDisabled`: Attempting to reveal weights when the commit-reveal mechanism is disabled.
        ///
        /// * `NoWeightsCommitFound`: Attempting to reveal weights without an existing commit.
        ///
        /// * `ExpiredWeightCommit`: Attempting to reveal a weight commit that has expired.
        ///
        /// * `RevealTooEarly`: Attempting to reveal weights outside the valid reveal period.
        ///
        /// * `InvalidRevealCommitHashNotMatch`: The revealed hash does not match any committed hash.
        ///
        /// * `InvalidInputLengths`: The input vectors are of mismatched lengths.
        #[pallet::call_index(98)]
        #[pallet::weight((Pallet::<T>::batch_reveal_weights_weight(*netuid, uids_list), DispatchClass::Normal, Pays::No))]
        pub fn batch_reveal_weights(
            origin: OriginFor<T>,
            netuid: NetUid,
            uids_list: Vec<Vec<u16>>,
            values_list: Vec<Vec<u16>>,
            salts_list: Vec<Vec<u16>>,
            version_keys: Vec<u64>,
        ) -> DispatchResult {
            Self::do_batch_reveal_weights(
                origin,
                netuid,
                uids_list,
                values_list,
                salts_list,
                version_keys,
            )
        }

        /// Allows delegates to decrease its take value.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        ///
        /// * `hotkey`: The hotkey we are delegating (must be owned by the coldkey).
        ///
        /// * `netuid`: Subnet ID to decrease take for.
        ///
        /// * `take`: The new stake proportion that this hotkey takes from delegations.
        ///        The new value can be between 0 and 11_796 parts and should be strictly
        ///        lower than the previous value. If T is the new value (rational number),
        ///        the the parameter is calculated as [65535 * T]. For example, 1% would be
        ///        [0.01 * 65535] = [655.35] = 655
        ///
        /// # Events
        /// * `TakeDecreased`: On successfully setting a decreased take for this hotkey.
        ///
        /// # Errors
        /// * `NotRegistered`: The hotkey we are delegating is not registered on the network.
        ///
        /// * `NonAssociatedColdKey`: The hotkey we are delegating is not owned by the calling coldkey.
        ///
        /// * `DelegateTakeTooLow`: The delegate is setting a take which is not lower than the previous.
        ///
        #[pallet::call_index(65)]
        #[pallet::weight((<T as crate::pallet::Config>::WeightInfo::decrease_take(), DispatchClass::Normal, Pays::Yes))]
        pub fn decrease_take(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            take: PerU16,
        ) -> DispatchResult {
            Self::do_decrease_take(origin, hotkey, take)
        }

        /// Allows delegates to increase its take value. This call is rate-limited.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        ///
        /// * `hotkey`: The hotkey we are delegating (must be owned by the coldkey).
        ///
        /// * `take`: The new stake proportion that this hotkey takes from delegations.
        ///        The new value can be between 0 and 11_796 parts and should be strictly
        ///        greater than the previous value. T is the new value (rational number),
        ///        the the parameter is calculated as [65535 * T]. For example, 1% would be
        ///        [0.01 * 65535] = [655.35] = 655
        ///
        /// # Events
        /// * `TakeIncreased`: On successfully setting a increased take for this hotkey.
        ///
        /// # Errors
        /// * `NotRegistered`: The hotkey we are delegating is not registered on the network.
        ///
        /// * `NonAssociatedColdKey`: The hotkey we are delegating is not owned by the calling coldkey.
        ///
        /// * `DelegateTakeTooHigh`: The delegate is setting a take which is not greater than the previous.
        ///
        #[pallet::call_index(66)]
        #[pallet::weight((<T as crate::pallet::Config>::WeightInfo::increase_take(), DispatchClass::Normal, Pays::Yes))]
        pub fn increase_take(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            take: PerU16,
        ) -> DispatchResult {
            Self::do_increase_take(origin, hotkey, take)
        }

        /// Adds stake to a hotkey. The call is made from a coldkey account.
        /// This delegates stake to the hotkey.
        ///
        /// # Note
        /// The coldkey account may own the hotkey, in which case they are
        /// delegating to themselves.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        ///
        /// * `hotkey`: The associated hotkey account.
        ///
        /// * `netuid`: Subnetwork UID.
        ///
        /// * `amount_staked`: The amount of stake to be added to the hotkey staking account.
        ///
        /// # Events
        /// * `StakeAdded`: On the successfully adding stake to a global account.
        ///
        /// # Errors
        /// * `NotEnoughBalanceToStake`: Not enough balance on the coldkey to add onto the global account.
        ///
        /// * `NonAssociatedColdKey`: The calling coldkey is not associated with this hotkey.
        ///
        /// * `BalanceWithdrawalError`: Errors stemming from transaction pallet.
        ///
        // Release compatibility: pending-dividend settlement still executes, but
        // stake calls retain the pre-487 weight schedule (including refunds).
        // The release owner explicitly accepts the additional actual block work.
        #[pallet::call_index(2)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::add_stake())]
        pub fn add_stake(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            amount_staked: TaoBalance,
        ) -> DispatchResult {
            Self::do_add_stake(origin, hotkey, netuid, amount_staked).map(|_| ())
        }

        /// Remove stake from the staking account. The call must be made
        /// from the coldkey account attached to the neuron metadata. Only this key
        /// has permission to make staking and unstaking requests.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        ///
        /// * `hotkey`: The associated hotkey account.
        ///
        /// * `netuid`: Subnetwork UID.
        ///
        /// * `amount_unstaked`: The amount of stake to be added to the hotkey staking account.
        ///
        /// # Events
        /// * `StakeRemoved`: On the successfully removing stake from the hotkey account.
        ///
        /// # Errors
        /// * `NotRegistered`: Thrown if the account we are attempting to unstake from is non existent.
        ///
        /// * `NonAssociatedColdKey`: Thrown if the coldkey does not own the hotkey we are unstaking from.
        ///
        /// * `NotEnoughStakeToWithdraw`: Thrown if there is not enough stake on the hotkey to withdwraw this amount.
        ///
        #[pallet::call_index(3)]
        #[pallet::weight((
            <T as crate::pallet::Config>::WeightInfo::remove_stake()
                    .saturating_sub(Pallet::<T>::unused_root_flow_weight(*netuid))
                .saturating_add(Pallet::<T>::lending_lock_change_weight())
                .saturating_add(Pallet::<T>::staking_hotkeys_walk_bound()),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn remove_stake(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            amount_unstaked: AlphaBalance,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            Self::with_actual_weight(
                Self::do_remove_stake(origin, hotkey, netuid, amount_unstaked),
                <T as crate::pallet::Config>::WeightInfo::remove_stake()
                    .saturating_sub(Self::unused_root_flow_weight(netuid))
                    .saturating_add(Self::lending_lock_actual_weight(&coldkey, netuid))
                    .saturating_add(Self::staking_hotkeys_walk_actual(&coldkey)),
            )
        }

        /// Serves or updates axon /prometheus information for the neuron associated with the caller. If the caller is
        /// already registered the metadata is updated. If the caller is not registered this call throws NotRegistered.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `version`: The bittensor version identifier.
        ///
        /// * `ip`: The endpoint ip information as a u128 encoded integer.
        ///
        /// * `port`: The endpoint port information as a u16 encoded integer.
        ///
        /// * `ip_type`: The endpoint ip version as a u8, 4 or 6.
        ///
        /// * `protocol`: UDP:1 or TCP:0.
        ///
        /// * `placeholder1`: Placeholder for further extra params.
        ///
        /// * `placeholder2`: Placeholder for further extra params.
        ///
        /// # Events
        /// * `AxonServed`: On successfully serving the axon info.
        ///
        /// # Errors
        /// * `MechanismDoesNotExist`: Attempting to set weights on a non-existent network.
        ///
        /// * `NotRegistered`: Attempting to set weights from a non registered account.
        ///
        /// * `InvalidIpType`: The ip type is not 4 or 6.
        ///
        /// * `InvalidIpAddress`: The numerically encoded ip address does not resolve to a proper ip.
        ///
        /// * `ServingRateLimitExceeded`: Attempting to set prometheus information withing the rate limit min.
        ///
        #[pallet::call_index(4)]
        #[pallet::weight((<T as crate::pallet::Config>::WeightInfo::serve_axon(), DispatchClass::Normal, Pays::No))]
        pub fn serve_axon(
            origin: OriginFor<T>,
            netuid: NetUid,
            version: u32,
            ip: u128,
            port: u16,
            ip_type: u8,
            protocol: u8,
            placeholder1: u8,
            placeholder2: u8,
        ) -> DispatchResult {
            Self::do_serve_axon(
                origin,
                netuid,
                version,
                ip,
                port,
                ip_type,
                protocol,
                placeholder1,
                placeholder2,
                None,
            )
        }

        /// Same as `serve_axon` but takes a certificate as an extra optional argument.
        /// Serves or updates axon /prometheus information for the neuron associated with the caller. If the caller is
        /// already registered the metadata is updated. If the caller is not registered this call throws NotRegistered.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `version`: The bittensor version identifier.
        ///
        /// * `ip`: The endpoint ip information as a u128 encoded integer.
        ///
        /// * `port`: The endpoint port information as a u16 encoded integer.
        ///
        /// * `ip_type`: The endpoint ip version as a u8, 4 or 6.
        ///
        /// * `protocol`: UDP:1 or TCP:0.
        ///
        /// * `placeholder1`: Placeholder for further extra params.
        ///
        /// * `placeholder2`: Placeholder for further extra params.
        ///
        /// * `certificate`: TLS certificate for inter neuron communitation.
        ///
        /// # Events
        /// * `AxonServed`: On successfully serving the axon info.
        ///
        /// # Errors
        /// * `MechanismDoesNotExist`: Attempting to set weights on a non-existent network.
        ///
        /// * `NotRegistered`: Attempting to set weights from a non registered account.
        ///
        /// * `InvalidIpType`: The ip type is not 4 or 6.
        ///
        /// * `InvalidIpAddress`: The numerically encoded ip address does not resolve to a proper ip.
        ///
        /// * `ServingRateLimitExceeded`: Attempting to set prometheus information withing the rate limit min.
        ///
        #[pallet::call_index(40)]
        #[pallet::weight((<T as crate::pallet::Config>::WeightInfo::serve_axon_tls(), DispatchClass::Normal, Pays::No))]
        pub fn serve_axon_tls(
            origin: OriginFor<T>,
            netuid: NetUid,
            version: u32,
            ip: u128,
            port: u16,
            ip_type: u8,
            protocol: u8,
            placeholder1: u8,
            placeholder2: u8,
            certificate: Vec<u8>,
        ) -> DispatchResult {
            Self::do_serve_axon(
                origin,
                netuid,
                version,
                ip,
                port,
                ip_type,
                protocol,
                placeholder1,
                placeholder2,
                Some(certificate),
            )
        }

        /// Set prometheus information for the neuron.
        /// # Arguments
        /// * `origin`: The signature of the calling hotkey.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `version`: The bittensor version identifier.
        ///
        /// * `ip`: The prometheus ip information as a u128 encoded integer.
        ///
        /// * `port`: The prometheus port information as a u16 encoded integer.
        ///
        /// * `ip_type`: The ip type v4 or v6.
        ///
        #[pallet::call_index(5)]
        #[pallet::weight((<T as crate::pallet::Config>::WeightInfo::serve_prometheus(), DispatchClass::Normal, Pays::No))]
        pub fn serve_prometheus(
            origin: OriginFor<T>,
            netuid: NetUid,
            version: u32,
            ip: u128,
            port: u16,
            ip_type: u8,
        ) -> DispatchResult {
            Self::do_serve_prometheus(origin, netuid, version, ip, port, ip_type)
        }

        /// Registers a new neuron to the subnetwork.
        ///
        /// # Arguments
        /// * `origin`: The signature of the calling hotkey.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `block_number`: Block hash used to prove work done.
        ///
        /// * `nonce`: Positive integer nonce used in POW.
        ///
        /// * `work`: Vector encoded bytes representing work done.
        ///
        /// * `hotkey`: Hotkey to be registered to the network.
        ///
        /// * `coldkey`: Associated coldkey account.
        ///
        /// # Events
        /// * `NeuronRegistered`: On successfully registering a uid to a neuron slot on a subnetwork.
        ///
        /// # Errors
        /// * `MechanismDoesNotExist`: Attempting to register to a non existent network.
        ///
        /// * `TooManyRegistrationsThisBlock`: This registration exceeds the total allowed on this network this block.
        ///
        /// * `HotKeyAlreadyRegisteredInSubNet`: The hotkey is already registered on this network.
        ///
        /// * `InvalidWorkBlock`: The work has been performed on a stale, future, or non existent block.
        ///
        /// * `InvalidDifficulty`: The work does not match the difficulty.
        ///
        /// * `InvalidSeal`: The seal is incorrect.
        ///
        #[pallet::call_index(6)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::register().saturating_add(Pallet::<T>::hotkey_owner_policy_weight().saturating_mul(1)))]
        pub fn register(
            origin: OriginFor<T>,
            netuid: NetUid,
            _block_number: u64,
            _nonce: u64,
            _work: Vec<u8>,
            hotkey: T::AccountId,
            _coldkey: T::AccountId,
        ) -> DispatchResultWithPostInfo {
            Self::do_register_with_post_info(origin, netuid, hotkey)
        }

        /// Register the hotkey to root network.
        ///
        /// Admission is burn-based: the coldkey pays the root burn price
        /// (demand-priced like subnet registration), recycled out of issuance.
        /// No prior stake is required. When the network is full, the
        /// lowest-staked non-immune member is pruned to make room.
        ///
        /// After a successful registration, the hotkey is auto-childkeyed
        /// to every existing subnet owner unless the validator opted out
        /// of auto parent delegation. Pruning a seat clears that
        /// validator's protocol auto-parent edges.
        ///
        /// Declared weight is `WeightInfo::root_register` plus the evicted hotkey's
        /// two possible pending-dividend flushes and a `TotalNetworks`-scaled
        /// `DbWeight` term for the per-subnet persist (and prune cleanup).
        /// Re-benchmark on reference hardware so the base measurement
        /// includes that work.
        #[pallet::call_index(62)]
        #[pallet::weight(Pallet::<T>::root_register_dispatch_weight())]
        pub fn root_register(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
        ) -> DispatchResultWithPostInfo {
            let (base, _) = Self::root_register_weight_parts();
            let mut work = crate::staking::BasketFlushWork::default();
            let result = Self::do_root_register_with_flush_work(origin, hotkey, &mut work);
            Self::with_actual_weight(result, base.saturating_add(Self::basket_flush_weight(work)))
        }

        /// User register a new subnetwork via burning token
        #[pallet::call_index(7)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::burned_register().saturating_add(Pallet::<T>::hotkey_owner_policy_weight().saturating_mul(1)))]
        pub fn burned_register(
            origin: OriginFor<T>,
            netuid: NetUid,
            hotkey: T::AccountId,
        ) -> DispatchResultWithPostInfo {
            Self::do_register_with_post_info(origin, netuid, hotkey)
        }

        /// Register by owner-enabled PoW, without TAO burn, collateral purchase,
        /// or transaction fee. The signing coldkey is bound into the proof.
        /// Transaction validation verifies the proof before pool admission.
        #[pallet::call_index(152)]
        #[pallet::weight((<T as crate::pallet::Config>::WeightInfo::pow_register().saturating_add(Pallet::<T>::hotkey_owner_policy_weight()), Pays::No))]
        pub fn pow_register(
            origin: OriginFor<T>,
            netuid: NetUid,
            work_block: u64,
            nonce: u64,
            work: [u8; 32],
            hotkey: T::AccountId,
        ) -> DispatchResult {
            Self::do_pow_register(origin, netuid, work_block, nonce, work, hotkey)
        }

        /// The extrinsic for user to change its hotkey in subnet or all subnets.
        ///
        /// # Arguments
        /// * `origin`: The origin of the transaction (must be signed by the coldkey).
        /// * `hotkey`: The old hotkey to be swapped.
        /// * `new_hotkey`: The new hotkey to replace the old one.
        /// * `netuid`: Optional subnet ID. If `Some`, swap only on that subnet; if `None`, swap on all subnets.
        #[deprecated(
            note = "Please use swap_hotkey_v2 instead. This extrinsic will be removed some time after June 2026."
        )]
        #[pallet::call_index(70)]
        #[pallet::weight((
            crate::Pallet::<T>::swap_hotkey_v2_dispatch_weight(&hotkey, &netuid, false),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn swap_hotkey(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            new_hotkey: T::AccountId,
            netuid: Option<NetUid>,
        ) -> DispatchResultWithPostInfo {
            Self::do_swap_hotkey(origin, &hotkey, &new_hotkey, netuid, false)
        }

        /// The extrinsic for user to change its hotkey in subnet or all subnets. This extrinsic is
        /// similar to swap_hotkey, but with keep_stake parameter bo be able to keep the stake when swapping
        /// a root key to a child key
        ///
        /// # Arguments
        /// * `origin`: The origin of the transaction (must be signed by the coldkey).
        /// * `hotkey`: The old hotkey to be swapped.
        /// * `new_hotkey`: The new hotkey to replace the old one.
        /// * `netuid`: Optional subnet ID. If `Some`, swap only on that subnet; if `None`, swap on all subnets.
        /// * `keep_stake`: If `true`, stake remains on the old hotkey and the rest metadata
        ///   is transferred to the new hotkey.
        #[allow(unknown_lints, benchmarked_weight_not_plugged)]
        #[pallet::call_index(72)]
        #[pallet::weight((
            crate::Pallet::<T>::swap_hotkey_v2_dispatch_weight(&hotkey, &netuid, *keep_stake),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn swap_hotkey_v2(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            new_hotkey: T::AccountId,
            netuid: Option<NetUid>,
            keep_stake: bool,
        ) -> DispatchResultWithPostInfo {
            Self::do_swap_hotkey(origin, &hotkey, &new_hotkey, netuid, keep_stake)
        }

        /// Swaps the signing coldkey to `destination_coldkey` after charging the key swap cost.
        ///
        /// The required field name differs from the former Root-only call so legacy
        /// named arguments fail to encode instead of changing which coldkey is swapped.
        ///
        /// Moves the coldkey's balance, stake, locks, subnets and hotkeys in one call.
        ///
        /// The `ColdkeySwapped` event is emitted on successful swap.
        #[pallet::call_index(200)] // Index 71 is reserved for the former Root-only layout.
        #[pallet::weight((Pallet::<T>::swap_coldkey_declared_weight(), DispatchClass::Normal, Pays::Yes))]
        pub fn swap_coldkey(
            origin: OriginFor<T>,
            destination_coldkey: T::AccountId,
        ) -> DispatchResultWithPostInfo {
            let old_coldkey = ensure_signed(origin)?;

            let base = <T as crate::pallet::Config>::WeightInfo::swap_coldkey();
            ensure!(
                old_coldkey != destination_coldkey,
                Self::fail_with_weight(Error::<T>::NewColdKeyIsSameWithOld, base)
            );
            Self::charge_swap_cost(&old_coldkey, Self::get_key_swap_cost()).map_err(|error| {
                Self::fail_with_weight(error, base.saturating_add(T::DbWeight::get().reads(2)))
            })?;
            let work = Self::do_swap_coldkey_tracked(&old_coldkey, &destination_coldkey).map_err(
                |(done, error)| Self::fail_with_weight(error, base.saturating_add(done)),
            )?;

            // We also clear any announcement, destination reservation, or dispute.
            Self::release_coldkey_swap_destination_reservation(&old_coldkey);
            ColdkeySwapAnnouncements::<T>::remove(&old_coldkey);
            Self::set_coldkey_swap_v2_policy_snapshot(&old_coldkey, None);
            ColdkeySwapDisputes::<T>::remove(old_coldkey);

            Ok((Some(Self::swap_coldkey_actual_weight(work)), Pays::Yes).into())
        }

        /// Sets the childkey take for a given hotkey.
        ///
        /// This function allows a coldkey to set the childkey take for a given hotkey.
        /// The childkey take determines the proportion of stake that the hotkey keeps for itself
        /// when distributing stake to its children.
        ///
        /// # Arguments
        /// * `origin`: The signature of the calling coldkey. Setting childkey take can only be done by the coldkey.
        ///
        /// * `hotkey`: The hotkey for which the childkey take will be set.
        ///
        /// * `take`: The new childkey take value. This is a ratio represented in parts per 65535,
        ///       where 65535 represents 100%.
        ///
        /// # Events
        /// * `ChildkeyTakeSet`: On successfully setting the childkey take for a hotkey.
        ///
        /// # Errors
        /// * `NonAssociatedColdKey`: The coldkey does not own the hotkey.
        /// * `InvalidChildkeyTake`: The provided take value is invalid (greater than the maximum allowed take).
        /// * `TxChildkeyTakeRateLimitExceeded`: The rate limit for changing childkey take has been exceeded.
        ///
        #[pallet::call_index(75)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::set_childkey_take())]
        pub fn set_childkey_take(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            take: PerU16,
        ) -> DispatchResult {
            let coldkey = ensure_signed(origin)?;

            // Call the utility function to set the childkey take
            Self::do_set_childkey_take(coldkey, hotkey, netuid, take)
        }

        // ---- SUDO ONLY FUNCTIONS ------------------------------------------------------------

        /// Sets the transaction rate limit for changing childkey take.
        ///
        /// This function can only be called by the root origin.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, must be root.
        /// * `tx_rate_limit`: The new rate limit in blocks.
        ///
        /// # Errors
        /// * `BadOrigin`: If the origin is not root.
        ///
        #[pallet::call_index(69)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::sudo_set_tx_childkey_take_rate_limit())]
        pub fn sudo_set_tx_childkey_take_rate_limit(
            origin: OriginFor<T>,
            tx_rate_limit: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            Self::set_tx_childkey_take_rate_limit(tx_rate_limit);
            Ok(())
        }

        /// Sets the minimum allowed childkey take.
        ///
        /// This function can only be called by the root origin.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, must be root.
        /// * `take`: The new minimum childkey take value.
        ///
        /// # Errors
        /// * `BadOrigin`: If the origin is not root.
        ///
        #[pallet::call_index(76)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_min_childkey_take())]
        pub fn sudo_set_min_childkey_take(origin: OriginFor<T>, take: PerU16) -> DispatchResult {
            ensure_root(origin)?;
            Self::set_min_childkey_take(take);
            Ok(())
        }

        /// Sets the maximum allowed childkey take.
        ///
        /// This function can only be called by the root origin.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, must be root.
        /// * `take`: The new maximum childkey take value.
        ///
        /// # Errors
        /// * `BadOrigin`: If the origin is not root.
        ///
        #[pallet::call_index(77)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_max_childkey_take())]
        pub fn sudo_set_max_childkey_take(origin: OriginFor<T>, take: PerU16) -> DispatchResult {
            ensure_root(origin)?;
            Self::set_max_childkey_take(take);
            Ok(())
        }

        /// User register a new subnetwork
        #[pallet::call_index(59)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::register_network().saturating_add(Pallet::<T>::hotkey_owner_policy_weight().saturating_mul(2)))]
        pub fn register_network(origin: OriginFor<T>, hotkey: T::AccountId) -> DispatchResult {
            Self::do_register_network(origin, &hotkey, 1, None).map(|_| ())
        }

        /// Facility extrinsic for user to get taken from faucet
        /// It is only available when pow-faucet feature enabled
        /// Just deployed in testnet and devnet for testing purpose
        #[pallet::call_index(60)]
        #[pallet::weight((Weight::from_parts(91_000_000, 0)
        .saturating_add(T::DbWeight::get().reads(27))
		.saturating_add(T::DbWeight::get().writes(22)), DispatchClass::Normal, Pays::No))]
        #[cfg(feature = "pow-faucet")]
        pub fn faucet(
            origin: OriginFor<T>,
            block_number: u64,
            nonce: u64,
            work: Vec<u8>,
        ) -> DispatchResult {
            if cfg!(feature = "pow-faucet") {
                return Self::do_faucet(origin, block_number, nonce, work);
            }

            Err(Error::<T>::FaucetDisabled.into())
        }

        /// Remove a user's subnetwork
        /// The caller must be the owner of the network
        #[pallet::call_index(61)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::dissolve_network())]
        pub fn dissolve_network(
            origin: OriginFor<T>,
            _coldkey: T::AccountId,
            netuid: NetUid,
        ) -> DispatchResult {
            ensure_root(origin)?;
            Self::ensure_beta_basket_seed_idle()?;
            Self::do_dissolve_network(netuid)
        }

        /// Set a single child for a given hotkey on a specified network.
        ///
        /// This function allows a coldkey to set a single child for a given hotkey on a specified network.
        /// The proportion of the hotkey's stake to be allocated to the child is also specified.
        ///
        /// # Arguments
        /// * `origin`: The signature of the calling coldkey. Setting a hotkey child can only be done by the coldkey.
        ///
        /// * `hotkey`: The hotkey which will be assigned the child.
        ///
        /// * `child`: The child which will be assigned to the hotkey.
        ///
        /// * `netuid`: The u16 network identifier where the childkey will exist.
        ///
        /// * `proportion`: Proportion of the hotkey's stake to be given to the child, the value must be u64 normalized.
        ///
        /// # Events
        /// * `ChildAddedSingular`: On successfully registering a child to a hotkey.
        ///
        /// # Errors
        /// * `MechanismDoesNotExist`: Attempting to register to a non-existent network.
        /// * `RegistrationNotPermittedOnRootSubnet`: Attempting to register a child on the root network.
        /// * `NonAssociatedColdKey`: The coldkey does not own the hotkey or the child is the same as the hotkey.
        /// * `HotKeyAccountNotExists`: The hotkey account does not exist.
        ///
        /// # Note
        /// 1. **Signature Verification**: Ensures that the caller has signed the transaction, verifying the coldkey.
        /// 2. **Root Network Check**: Ensures that the delegation is not on the root network, as child hotkeys are not valid on the root.
        /// 3. **Network Existence Check**: Ensures that the specified network exists.
        /// 4. **Ownership Verification**: Ensures that the coldkey owns the hotkey.
        /// 5. **Hotkey Account Existence Check**: Ensures that the hotkey account already exists.
        /// 6. **Child-Hotkey Distinction**: Ensures that the child is not the same as the hotkey.
        /// 7. **Old Children Cleanup**: Removes the hotkey from the parent list of its old children.
        /// 8. **New Children Assignment**: Assigns the new child to the hotkey and updates the parent list for the new child.
        // TODO: Benchmark this call
        #[pallet::call_index(67)]
        #[pallet::weight((<T as Config>::WeightInfo::set_children(children.len() as u32), DispatchClass::Normal, Pays::Yes))]
        pub fn set_children(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            children: Vec<(u64, T::AccountId)>,
        ) -> DispatchResultWithPostInfo {
            Self::do_schedule_children(origin, hotkey, netuid, children)?;
            Ok(().into())
        }

        /// Schedules a coldkey swap operation to be executed at a future block.
        ///
        /// # Note
        /// This function is deprecated; please migrate to `swap_coldkey`.
        #[pallet::call_index(73)]
        #[pallet::weight(<T as Config>::WeightInfo::schedule_swap_coldkey())]
        #[deprecated(note = "Deprecated, please migrate to `swap_coldkey`")]
        pub fn schedule_swap_coldkey(
            _origin: OriginFor<T>,
            _new_coldkey: T::AccountId,
        ) -> DispatchResult {
            Err(Error::<T>::Deprecated.into())
        }

        /// Set prometheus information for the neuron.
        /// # Arguments
        /// * `origin`: The signature of the calling hotkey.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `version`: The bittensor version identifier.
        ///
        /// * `ip`: The prometheus ip information as a u128 encoded integer.
        ///
        /// * `port`: The prometheus port information as a u16 encoded integer.
        ///
        /// * `ip_type`: The ip type v4 or v6.
        ///
        #[pallet::call_index(68)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::set_identity())]
        pub fn set_identity(
            origin: OriginFor<T>,
            name: Vec<u8>,
            url: Vec<u8>,
            github_repo: Vec<u8>,
            image: Vec<u8>,
            discord: Vec<u8>,
            description: Vec<u8>,
            additional: Vec<u8>,
        ) -> DispatchResult {
            Self::do_set_identity(
                origin,
                name,
                url,
                github_repo,
                image,
                discord,
                description,
                additional,
            )
        }

        /// Set the identity information for a subnet.
        /// # Arguments
        /// * `origin`: The signature of the calling coldkey, which must be the owner of the subnet.
        ///
        /// * `netuid`: The unique network identifier of the subnet.
        ///
        /// * `subnet_name`: The name of the subnet.
        ///
        /// * `github_repo`: The GitHub repository associated with the subnet identity.
        ///
        /// * `subnet_contact`: The contact information for the subnet.
        #[pallet::call_index(78)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::set_subnet_identity())]
        pub fn set_subnet_identity(
            origin: OriginFor<T>,
            netuid: NetUid,
            subnet_name: Vec<u8>,
            github_repo: Vec<u8>,
            subnet_contact: Vec<u8>,
            subnet_url: Vec<u8>,
            discord: Vec<u8>,
            description: Vec<u8>,
            logo_url: Vec<u8>,
            additional: Vec<u8>,
        ) -> DispatchResult {
            Self::do_set_subnet_identity(
                origin,
                netuid,
                subnet_name,
                github_repo,
                subnet_contact,
                subnet_url,
                discord,
                description,
                logo_url,
                additional,
            )
        }

        /// User register a new subnetwork
        #[pallet::call_index(79)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::register_network_with_identity().saturating_add(Pallet::<T>::hotkey_owner_policy_weight().saturating_mul(2)))]
        pub fn register_network_with_identity(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            identity: Option<SubnetIdentityOfV3>,
        ) -> DispatchResult {
            Self::do_register_network(origin, &hotkey, 1, identity).map(|_| ())
        }

        /// The implementation for the extrinsic unstake_all: Removes all stake from a hotkey account across all subnets and adds it onto a coldkey.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        ///
        /// * `hotkey`: The associated hotkey account.
        ///
        /// # Events
        /// * `StakeRemoved`: On the successfully removing stake from the hotkey account.
        ///
        /// # Errors
        /// * `NotRegistered`: Thrown if the account we are attempting to unstake from is non existent.
        ///
        /// * `NonAssociatedColdKey`: Thrown if the coldkey does not own the hotkey we are unstaking from.
        ///
        /// * `NotEnoughStakeToWithdraw`: Thrown if there is not enough stake on the hotkey to withdraw this amount.
        ///
        /// * `TxRateLimitExceeded`: Thrown if key has hit transaction rate limit.
        ///
        /// The declared weight covers up to [`crate::MAX_UNSTAKE_ALL_LEGS`] positions
        /// (one `remove_stake` plus a `StakingHotkeys` walk each) and is refunded to
        /// the subnets actually visited and unstaked. Remaining positions stay for a
        /// later call so the envelope fits the normal-class block.
        #[pallet::call_index(83)]
        #[pallet::weight(Pallet::<T>::unstake_all_declared_weight_for(&hotkey))]
        pub fn unstake_all(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            let work = Self::do_unstake_all_tracked(origin, hotkey).map_err(|(done, error)| {
                Self::fail_with_weight(error, Self::unstake_all_actual_weight(&coldkey, done))
            })?;
            Ok((
                Some(Self::unstake_all_actual_weight(&coldkey, work)),
                Pays::Yes,
            )
                .into())
        }

        /// The implementation for the extrinsic unstake_all: Removes all stake from a hotkey account across all subnets and adds it onto a coldkey.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        ///
        /// * `hotkey`: The associated hotkey account.
        ///
        /// # Events
        /// * `StakeRemoved`: On the successfully removing stake from the hotkey account.
        ///
        /// # Errors
        /// * `NotRegistered`: Thrown if the account we are attempting to unstake from is non existent.
        ///
        /// * `NonAssociatedColdKey`: Thrown if the coldkey does not own the hotkey we are unstaking from.
        ///
        /// * `NotEnoughStakeToWithdraw`: Thrown if there is not enough stake on the hotkey to withdraw this amount.
        ///
        /// * `TxRateLimitExceeded`: Thrown if key has hit transaction rate limit.
        ///
        /// The declared weight covers up to [`crate::MAX_UNSTAKE_ALL_LEGS`] positions
        /// (one `remove_stake` plus a `StakingHotkeys` walk each) and is refunded to
        /// the subnets actually visited and unstaked. Remaining positions stay for a
        /// later call so the envelope fits the normal-class block.
        #[pallet::call_index(84)]
        #[pallet::weight(Pallet::<T>::unstake_all_alpha_declared_weight_for(&hotkey))]
        pub fn unstake_all_alpha(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            let work =
                Self::do_unstake_all_alpha_tracked(origin, hotkey).map_err(|(done, error)| {
                    Self::fail_with_weight(
                        error,
                        Self::unstake_all_alpha_actual_weight(&coldkey, done),
                    )
                })?;
            Ok((
                Some(Self::unstake_all_alpha_actual_weight(&coldkey, work)),
                Pays::Yes,
            )
                .into())
        }

        /// The implementation for the extrinsic move_stake: Moves specified amount of stake from a hotkey to another across subnets.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        ///
        /// * `origin_hotkey`: The hotkey account to move stake from.
        ///
        /// * `destination_hotkey`: The hotkey account to move stake to.
        ///
        /// * `origin_netuid`: The subnet ID to move stake from.
        ///
        /// * `destination_netuid`: The subnet ID to move stake to.
        ///
        /// * `alpha_amount`: The alpha stake amount to move. `AlphaBalance::MAX`
        ///   means the live origin position at execution (so a preceding
        ///   `claim_root_with_hotkey` in the same batch is included).
        ///
        #[pallet::call_index(85)]
        #[pallet::weight((
            <T as crate::pallet::Config>::WeightInfo::move_stake()
                .saturating_add(Pallet::<T>::lending_lock_change_weight().saturating_mul(2))
                .saturating_add(Pallet::<T>::staking_hotkeys_walk_bound()),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn move_stake(
            origin: OriginFor<T>,
            origin_hotkey: T::AccountId,
            destination_hotkey: T::AccountId,
            origin_netuid: NetUid,
            destination_netuid: NetUid,
            alpha_amount: AlphaBalance,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            Self::with_actual_weight(
                Self::do_move_stake(
                    origin,
                    origin_hotkey,
                    destination_hotkey,
                    origin_netuid,
                    destination_netuid,
                    alpha_amount,
                ),
                <T as crate::pallet::Config>::WeightInfo::move_stake()
                    .saturating_add(Self::lending_lock_actual_weight(&coldkey, origin_netuid))
                    .saturating_add(Self::lending_lock_actual_weight(
                        &coldkey,
                        destination_netuid,
                    ))
                    .saturating_add(Self::staking_hotkeys_walk_actual(&coldkey)),
            )
        }

        /// Transfers a specified amount of stake from one coldkey to another, optionally across subnets,
        /// while keeping the same hotkey.
        ///
        /// # Arguments
        /// * `origin`: The origin of the transaction, which must be signed by the `origin_coldkey`.
        /// * `destination_coldkey`: The coldkey to which the stake is transferred.
        /// * `hotkey`: The hotkey associated with the stake.
        /// * `origin_netuid`: The network/subnet ID to move stake from.
        /// * `destination_netuid`: The network/subnet ID to move stake to (for cross-subnet transfer).
        /// * `alpha_amount`: The amount of stake to transfer. `AlphaBalance::MAX` means the
        ///   live origin position at execution.
        ///
        /// # Errors
        /// * `BadOrigin`: The transaction is not signed.
        /// * `SubnetNotExists`: Either `origin_netuid` or `destination_netuid` does not exist.
        /// * `SubtokenDisabled`: The subtoken is disabled on the origin or destination subnet.
        /// * `HotKeyAccountNotExists`: The `hotkey` account does not exist.
        /// * `NotEnoughStakeToWithdraw`: The `(origin_coldkey, hotkey, origin_netuid)` position has less stake than `alpha_amount`.
        /// * `InsufficientLiquidity`: The swap simulation on the origin subnet fails.
        /// * `AmountTooLow`: The TAO-equivalent of the transfer is below the minimum stake requirement.
        /// * `TransferDisallowed`: Transfers are disabled on the origin or destination subnet.
        /// * `StakeUnavailable`: The remaining stake would not cover the locked amount on the origin subnet.
        /// * `CannotUseSystemAccount`: The destination coldkey is the protocol-owned basket escrow.
        ///
        /// # Events
        /// May emit a `StakeTransferred` event on success.
        #[pallet::call_index(86)]
        #[pallet::weight((
            <T as crate::pallet::Config>::WeightInfo::transfer_stake()
                .saturating_add(Pallet::<T>::lending_lock_change_weight().saturating_mul(2))
                .saturating_add(crate::weights::flow_exit(T::DbWeight::get()))
                .saturating_add(Pallet::<T>::staking_hotkeys_walk_bound()),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn transfer_stake(
            origin: OriginFor<T>,
            destination_coldkey: T::AccountId,
            hotkey: T::AccountId,
            origin_netuid: NetUid,
            destination_netuid: NetUid,
            alpha_amount: AlphaBalance,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            Self::with_actual_weight(
                Self::do_transfer_stake(
                    origin,
                    destination_coldkey,
                    hotkey,
                    origin_netuid,
                    destination_netuid,
                    alpha_amount,
                ),
                <T as crate::pallet::Config>::WeightInfo::transfer_stake()
                    .saturating_add(Self::lending_lock_actual_weight(&coldkey, origin_netuid))
                    .saturating_add(Self::lending_lock_actual_weight(
                        &coldkey,
                        destination_netuid,
                    ))
                    .saturating_add(Self::staking_hotkeys_walk_actual(&coldkey))
                    // The base includes the collection check. A coldkey swap
                    // also uses that base, but moves flow only once per subnet.
                    .saturating_add(if FlowStartBlock::<T>::exists() {
                        crate::weights::flow_exit(T::DbWeight::get())
                    } else {
                        Weight::zero()
                    }),
            )
        }

        /// Swaps a specified amount of stake from one subnet to another, while keeping the same coldkey and hotkey.
        ///
        /// # Arguments
        /// * `origin`: The origin of the transaction, which must be signed by the coldkey that owns the `hotkey`.
        /// * `hotkey`: The hotkey whose stake is being swapped.
        /// * `origin_netuid`: The network/subnet ID from which stake is removed.
        /// * `destination_netuid`: The network/subnet ID to which stake is added.
        /// * `alpha_amount`: The amount of stake to swap. `AlphaBalance::MAX` means the live
        ///   origin position at execution.
        ///
        /// # Errors
        /// * `BadOrigin`: The transaction is not signed.
        /// * `SameNetuid`: `origin_netuid` and `destination_netuid` are the same.
        /// * `SubnetNotExists`: Either `origin_netuid` or `destination_netuid` does not exist.
        /// * `SubtokenDisabled`: The subtoken is disabled on the origin or destination subnet.
        /// * `HotKeyAccountNotExists`: The `hotkey` account does not exist.
        /// * `NotEnoughStakeToWithdraw`: The `(coldkey, hotkey, origin_netuid)` position has less stake than `alpha_amount`.
        /// * `InsufficientLiquidity`: The swap simulation on the origin subnet fails.
        /// * `AmountTooLow`: The TAO-equivalent of the swap is below the minimum stake requirement.
        /// * `StakeUnavailable`: The remaining stake would not cover the locked amount on the origin subnet.
        ///
        /// # Events
        /// May emit a `StakeSwapped` event on success.
        #[pallet::call_index(87)]
        #[pallet::weight((
            <T as crate::pallet::Config>::WeightInfo::swap_stake()
                .saturating_add(Pallet::<T>::lending_lock_change_weight().saturating_mul(2))
                .saturating_add(Pallet::<T>::staking_hotkeys_walk_bound()),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn swap_stake(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            origin_netuid: NetUid,
            destination_netuid: NetUid,
            alpha_amount: AlphaBalance,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            Self::with_actual_weight(
                Self::do_swap_stake(
                    origin,
                    hotkey,
                    origin_netuid,
                    destination_netuid,
                    alpha_amount,
                ),
                <T as crate::pallet::Config>::WeightInfo::swap_stake()
                    .saturating_add(Self::lending_lock_actual_weight(&coldkey, origin_netuid))
                    .saturating_add(Self::lending_lock_actual_weight(
                        &coldkey,
                        destination_netuid,
                    ))
                    .saturating_add(Self::staking_hotkeys_walk_actual(&coldkey)),
            )
        }

        /// Adds stake to a hotkey on a subnet with a price limit.
        /// This extrinsic allows to specify the limit price for alpha token
        /// at which or better (lower) the staking should execute.
        ///
        /// In case if slippage occurs and the price shall move beyond the limit
        /// price, the staking order may execute only partially or not execute
        /// at all.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        ///
        /// * `hotkey`: The associated hotkey account.
        ///
        /// * `netuid`: Subnetwork UID.
        ///
        /// * `amount_staked`: The amount of stake to be added to the hotkey staking account.
        ///
        /// * `limit_price`: The limit price expressed in units of RAO per one Alpha.
        ///
        /// * `allow_partial`: Allows partial execution of the amount. If set to false, this becomes
        ///       fill or kill type of order.
        ///
        /// # Events
        /// * `StakeAdded`: On the successfully adding stake to a global account.
        ///
        /// # Errors
        /// * `NotEnoughBalanceToStake`: Not enough balance on the coldkey to add onto the global account.
        ///
        /// * `NonAssociatedColdKey`: The calling coldkey is not associated with this hotkey.
        ///
        /// * `BalanceWithdrawalError`: Errors stemming from transaction pallet.
        ///
        #[pallet::call_index(88)]
        #[pallet::weight(
            <T as crate::pallet::Config>::WeightInfo::add_stake_limit()
                .saturating_add(Pallet::<T>::lending_lock_change_weight())
        )]
        pub fn add_stake_limit(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            amount_staked: TaoBalance,
            limit_price: TaoBalance,
            allow_partial: bool,
        ) -> DispatchResult {
            Self::do_add_stake_limit(
                origin,
                hotkey,
                netuid,
                amount_staked,
                limit_price,
                allow_partial,
            )
            .map(|_| ())
        }

        /// Removes stake from a hotkey on a subnet with a price limit.
        /// This extrinsic allows to specify the limit price for alpha token
        /// at which or better (higher) the staking should execute.
        ///
        /// In case if slippage occurs and the price shall move beyond the limit
        /// price, the staking order may execute only partially or not execute
        /// at all.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        ///
        /// * `hotkey`: The associated hotkey account.
        ///
        /// * `netuid`: Subnetwork UID.
        ///
        /// * `amount_unstaked`: The amount of stake to be added to the hotkey staking account.
        ///
        /// * `limit_price`: The limit price expressed in units of RAO per one Alpha.
        ///
        /// * `allow_partial`: Allows partial execution of the amount. If set to false, this becomes
        ///       fill or kill type of order.
        ///
        /// # Events
        /// * `StakeRemoved`: On the successfully removing stake from the hotkey account.
        ///
        /// # Errors
        /// * `NotRegistered`: Thrown if the account we are attempting to unstake from is non existent.
        ///
        /// * `NonAssociatedColdKey`: Thrown if the coldkey does not own the hotkey we are unstaking from.
        ///
        /// * `NotEnoughStakeToWithdraw`: Thrown if there is not enough stake on the hotkey to withdwraw this amount.
        ///
        #[pallet::call_index(89)]
        #[pallet::weight((
            <T as crate::pallet::Config>::WeightInfo::remove_stake_limit()
                    .saturating_sub(Pallet::<T>::unused_root_flow_weight(*netuid))
                .saturating_add(Pallet::<T>::lending_lock_change_weight())
                .saturating_add(Pallet::<T>::staking_hotkeys_walk_bound()),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn remove_stake_limit(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            amount_unstaked: AlphaBalance,
            limit_price: TaoBalance,
            allow_partial: bool,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            Self::with_actual_weight(
                Self::do_remove_stake_limit(
                    origin,
                    hotkey,
                    netuid,
                    amount_unstaked,
                    limit_price,
                    allow_partial,
                ),
                <T as crate::pallet::Config>::WeightInfo::remove_stake_limit()
                    .saturating_sub(Self::unused_root_flow_weight(netuid))
                    .saturating_add(Self::lending_lock_actual_weight(&coldkey, netuid))
                    .saturating_add(Self::staking_hotkeys_walk_actual(&coldkey)),
            )
        }

        /// Swaps a specified amount of stake from one subnet to another, while keeping the same coldkey and hotkey.
        ///
        /// # Arguments
        /// * `origin`: The origin of the transaction, which must be signed by the coldkey that owns the `hotkey`.
        /// * `hotkey`: The hotkey whose stake is being swapped.
        /// * `origin_netuid`: The network/subnet ID from which stake is removed.
        /// * `destination_netuid`: The network/subnet ID to which stake is added.
        /// * `alpha_amount`: The amount of stake to swap. `AlphaBalance::MAX` means the live
        ///   origin position at execution.
        /// * `limit_price`: The limit price expressed in units of RAO per one Alpha.
        /// * `allow_partial`: Allows partial execution of the amount. If set to false, this becomes fill or kill type of order.
        ///
        /// # Errors
        /// * `BadOrigin`: The transaction is not signed.
        /// * `SameNetuid`: `origin_netuid` and `destination_netuid` are the same.
        /// * `SubnetNotExists`: Either `origin_netuid` or `destination_netuid` does not exist.
        /// * `SubtokenDisabled`: The subtoken is disabled on the origin or destination subnet.
        /// * `HotKeyAccountNotExists`: The `hotkey` account does not exist.
        /// * `NotEnoughStakeToWithdraw`: The `(coldkey, hotkey, origin_netuid)` position has less stake than `alpha_amount`.
        /// * `InsufficientLiquidity`: The swap simulation on the origin subnet fails.
        /// * `AmountTooLow`: The TAO-equivalent of the swap is below the minimum stake requirement.
        /// * `SlippageTooHigh`: `allow_partial` is false and the amount would cross the limit price.
        /// * `StakeUnavailable`: The remaining stake would not cover the locked amount on the origin subnet.
        ///
        /// # Events
        /// May emit a `StakeSwapped` event on success.
        #[pallet::call_index(90)]
        #[pallet::weight((
            <T as crate::pallet::Config>::WeightInfo::swap_stake_limit()
                .saturating_add(Pallet::<T>::lending_lock_change_weight().saturating_mul(2))
                .saturating_add(Pallet::<T>::staking_hotkeys_walk_bound()),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn swap_stake_limit(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            origin_netuid: NetUid,
            destination_netuid: NetUid,
            alpha_amount: AlphaBalance,
            limit_price: TaoBalance,
            allow_partial: bool,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            Self::with_actual_weight(
                Self::do_swap_stake_limit(
                    origin,
                    hotkey,
                    origin_netuid,
                    destination_netuid,
                    alpha_amount,
                    limit_price,
                    allow_partial,
                ),
                <T as crate::pallet::Config>::WeightInfo::swap_stake_limit()
                    .saturating_add(Self::lending_lock_actual_weight(&coldkey, origin_netuid))
                    .saturating_add(Self::lending_lock_actual_weight(
                        &coldkey,
                        destination_netuid,
                    ))
                    .saturating_add(Self::staking_hotkeys_walk_actual(&coldkey)),
            )
        }

        /// Moves stake from one hotkey to another and, when the subnets differ,
        /// protects the swap with a relative price limit.
        ///
        /// `limit_price` is the minimum acceptable destination-alpha per
        /// origin-alpha ratio, scaled by 1e9. When `allow_partial` is false the
        /// call is fill-or-kill; otherwise it moves only the amount executable
        /// before the limit is crossed. `alpha_amount` of `AlphaBalance::MAX`
        /// means the live origin position at execution.
        #[pallet::call_index(149)]
        #[pallet::weight((
            <T as crate::pallet::Config>::WeightInfo::move_stake_limit()
                .saturating_add(Pallet::<T>::lending_lock_change_weight().saturating_mul(2))
                .saturating_add(Pallet::<T>::staking_hotkeys_walk_bound()),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn move_stake_limit(
            origin: OriginFor<T>,
            origin_hotkey: T::AccountId,
            destination_hotkey: T::AccountId,
            origin_netuid: NetUid,
            destination_netuid: NetUid,
            alpha_amount: AlphaBalance,
            limit_price: TaoBalance,
            allow_partial: bool,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            Self::with_actual_weight(
                Self::do_move_stake_limit(
                    origin,
                    origin_hotkey,
                    destination_hotkey,
                    origin_netuid,
                    destination_netuid,
                    alpha_amount,
                    limit_price,
                    allow_partial,
                ),
                <T as crate::pallet::Config>::WeightInfo::move_stake_limit()
                    .saturating_add(Self::lending_lock_actual_weight(&coldkey, origin_netuid))
                    .saturating_add(Self::lending_lock_actual_weight(
                        &coldkey,
                        destination_netuid,
                    ))
                    .saturating_add(Self::staking_hotkeys_walk_actual(&coldkey)),
            )
        }

        /// Attempts to associate a hotkey with a coldkey.
        ///
        /// # Arguments
        /// * `origin`: The origin of the transaction, which must be signed by the coldkey that owns the `hotkey`.
        /// * `hotkey`: The hotkey to associate with the coldkey.
        ///
        /// # Note
        /// Will charge based on the weight even if the hotkey is already associated with a coldkey.
        #[pallet::call_index(91)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::try_associate_hotkey().saturating_add(Pallet::<T>::hotkey_owner_policy_weight().saturating_mul(1)))]
        pub fn try_associate_hotkey(origin: OriginFor<T>, hotkey: T::AccountId) -> DispatchResult {
            let coldkey = ensure_signed(origin)?;

            Self::do_try_associate_hotkey(&coldkey, &hotkey)?;

            Ok(())
        }

        /// Initiates a call on a subnet.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be signed by the subnet owner.
        /// * `netuid`: The unique identifier of the subnet on which the call is being initiated.
        ///
        /// # Events
        /// Emits a `FirstEmissionBlockNumberSet` event on success.
        #[pallet::call_index(92)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::start_call())]
        pub fn start_call(origin: OriginFor<T>, netuid: NetUid) -> DispatchResult {
            Self::do_start_call(origin, netuid)?;
            Ok(())
        }

        /// Attempts to associate a hotkey with an EVM key.
        ///
        /// The signature will be checked to see if the recovered public key matches the `evm_key` provided.
        ///
        /// The EVM key is expected to sign the message according to this formula to produce the signature:
        /// ```text
        /// keccak_256(hotkey ++ keccak_256(block_number))
        /// ```
        ///
        /// # Arguments
        /// * `origin`: The origin of the transaction, which must be signed by the `hotkey`.
        /// * `netuid`: The netuid that the `hotkey` belongs to.
        /// * `evm_key`: The EVM key to associate with the `hotkey`.
        /// * `block_number`: The block number used in the `signature`.
        /// * `signature`: A signed message by the `evm_key` containing the `hotkey` and the hashed `block_number`.
        ///
        /// # Errors
        /// * `BadOrigin`: The transaction is not signed.
        /// * `SubnetNotExists`: The subnet identified by `netuid` does not exist.
        /// * `NonAssociatedColdKey`: The hotkey is not associated with a coldkey.
        /// * `HotKeyNotRegisteredInSubNet`: The hotkey is not registered on the subnet identified by `netuid`.
        /// * `EvmKeyAssociateRateLimitExceeded`: The association rate limit has not elapsed since the last association.
        /// * `InvalidIdentity`: The public key cannot be recovered from the signature.
        /// * `UnableToRecoverPublicKey`: The recovered public key cannot be parsed.
        /// * `InvalidRecoveredPublicKey`: The EVM key recovered from the signature does not match the given `evm_key`.
        /// * `EvmKeyAssociationLimitExceeded`: The EVM key is already associated with the maximum number of UIDs.
        ///
        /// # Events
        /// May emit a `EvmKeyAssociated` event on success
        #[pallet::call_index(93)]
        #[pallet::weight((
            <T as crate::pallet::Config>::WeightInfo::associate_evm_key().saturating_add(
                <<T as crate::pallet::Config>::HotkeyOwnerPolicy as crate::HotkeyOwnerPolicy<
                    T::AccountId,
                >>::ethereum_authority_weight(),
            ),
            DispatchClass::Normal,
            Pays::No
        ))]
        pub fn associate_evm_key(
            origin: OriginFor<T>,
            netuid: NetUid,
            evm_key: H160,
            block_number: u64,
            signature: Signature,
        ) -> DispatchResult {
            Self::do_associate_evm_key(origin, netuid, evm_key, block_number, signature)
        }

        /// Associate a migrated H160 with its registered validator hotkey.
        /// The hotkey and the H160's mapped account must approve a two-of-two multisig.
        /// A shared hotkey and mapped account may sign directly.
        #[pallet::call_index(179)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::associate_pq_evm_key()
            .saturating_add(<T::HotkeyOwnerPolicy as crate::HotkeyOwnerPolicy<T::AccountId>>::pq_evm_association_weight()))]
        pub fn associate_pq_evm_key(
            origin: OriginFor<T>,
            netuid: NetUid,
            hotkey: T::AccountId,
            evm_key: H160,
        ) -> DispatchResult {
            Self::do_associate_pq_evm_key(origin, netuid, hotkey, evm_key)
        }

        /// Recycles alpha from a cold/hot key pair, reducing AlphaOut on a subnet
        ///
        /// # Arguments
        /// * `origin`: The origin of the call (must be signed by the coldkey)
        /// * `hotkey`: The hotkey account
        /// * `amount`: The amount of alpha to recycle
        /// * `netuid`: The subnet ID
        ///
        /// # Events
        /// Emits a `TokensRecycled` event on success.
        #[pallet::call_index(101)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::recycle_alpha())]
        pub fn recycle_alpha(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            amount: AlphaBalance,
            netuid: NetUid,
        ) -> DispatchResult {
            Self::do_recycle_alpha(origin, hotkey, amount, netuid).map(|_| ())
        }

        /// Burns alpha from a cold/hot key pair without reducing `AlphaOut`
        ///
        /// # Arguments
        /// * `origin`: The origin of the call (must be signed by the coldkey)
        /// * `hotkey`: The hotkey account
        /// * `amount`: The amount of alpha to burn
        /// * `netuid`: The subnet ID
        ///
        /// # Events
        /// Emits a `TokensBurned` event on success.
        #[pallet::call_index(102)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::burn_alpha())]
        pub fn burn_alpha(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            amount: AlphaBalance,
            netuid: NetUid,
        ) -> DispatchResult {
            Self::do_burn_alpha(origin, hotkey, amount, netuid).map(|_| ())
        }

        /// Sets the pending childkey cooldown ceiling (in blocks). Root only.
        ///
        /// Scheduling delay is `min(cooldown, subnet tempo)`. Values at or above
        /// tempo (including the default 7_200) yield a one-tempo activation delay;
        /// smaller values shorten it (0 disables the delay, used in tests).
        #[pallet::call_index(109)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::set_pending_childkey_cooldown())]
        pub fn set_pending_childkey_cooldown(
            origin: OriginFor<T>,
            cooldown: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            PendingChildKeyCooldown::<T>::put(cooldown);
            Ok(())
        }

        /// Removes all stake from a hotkey on a subnet with a price limit.
        /// This extrinsic allows to specify the limit price for alpha token
        /// at which or better (higher) the staking should execute.
        /// Without limit_price it remove all the stake similar to `remove_stake` extrinsic
        #[pallet::call_index(103)]
        #[pallet::weight((
            <T as crate::pallet::Config>::WeightInfo::remove_stake_full_limit()
                    .saturating_sub(Pallet::<T>::unused_root_flow_weight(*netuid))
                .saturating_add(Pallet::<T>::lending_lock_change_weight())
                .saturating_add(Pallet::<T>::staking_hotkeys_walk_bound()),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn remove_stake_full_limit(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            limit_price: Option<TaoBalance>,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            Self::with_actual_weight(
                Self::do_remove_stake_full_limit(origin, hotkey, netuid, limit_price),
                <T as crate::pallet::Config>::WeightInfo::remove_stake_full_limit()
                    .saturating_sub(Self::unused_root_flow_weight(netuid))
                    .saturating_add(Self::lending_lock_actual_weight(&coldkey, netuid))
                    .saturating_add(Self::staking_hotkeys_walk_actual(&coldkey)),
            )
        }

        /// Register a new leased network.
        ///
        /// The crowdloan's contributions are used to compute the share of the emissions that the contributors
        /// will receive as dividends.
        ///
        /// The leftover cap is refunded to the contributors and the beneficiary.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        ///
        /// * `emissions_share`: The share of the emissions that the contributors will receive as dividends.
        ///
        /// * `end_block`: The block at which the lease will end. If not defined, the lease is perpetual.
        #[pallet::call_index(110)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::register_leased_network(T::MaxContributors::get()).saturating_add(Pallet::<T>::hotkey_owner_policy_weight().saturating_mul(2)))]
        pub fn register_leased_network(
            origin: OriginFor<T>,
            emissions_share: Percent,
            end_block: Option<BlockNumberFor<T>>,
        ) -> DispatchResultWithPostInfo {
            Self::do_register_leased_network(origin, emissions_share, end_block)
        }

        /// Terminate a lease.
        ///
        /// The beneficiary can terminate the lease after the end block has passed and get the subnet ownership.
        /// The subnet is transferred to the beneficiary and the lease is removed from storage.
        ///
        /// **The hotkey must be owned by the beneficiary coldkey.**
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        ///
        /// * `lease_id`: The ID of the lease to terminate.
        ///
        /// * `hotkey`: The hotkey of the beneficiary to mark as subnet owner hotkey.
        #[pallet::call_index(111)]
        #[pallet::weight(Pallet::<T>::terminate_lease_declared_weight())]
        pub fn terminate_lease(
            origin: OriginFor<T>,
            lease_id: LeaseId,
            hotkey: T::AccountId,
        ) -> DispatchResultWithPostInfo {
            Self::do_terminate_lease(origin, lease_id, hotkey)
        }

        /// Updates the symbol for a subnet.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, which must be the subnet owner or root.
        /// * `netuid`: The unique identifier of the subnet on which the symbol is being set.
        /// * `symbol`: The symbol to set for the subnet.
        ///
        /// # Errors
        /// * `BadOrigin`: The transaction is not signed by the subnet owner or root.
        /// * `SubnetNotExists`: The subnet identified by `netuid` does not exist.
        /// * `SymbolDoesNotExist`: The symbol is not one of the recognized symbols.
        /// * `SymbolAlreadyInUse`: The symbol is already in use by another subnet.
        ///
        /// # Events
        /// Emits a `SymbolUpdated` event on success.
        #[pallet::call_index(112)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::update_symbol())]
        pub fn update_symbol(
            origin: OriginFor<T>,
            netuid: NetUid,
            symbol: Vec<u8>,
        ) -> DispatchResult {
            Self::ensure_subnet_owner_or_root(origin, netuid)?;
            ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);

            Self::ensure_symbol_exists(&symbol)?;
            Self::ensure_symbol_available(&symbol)?;

            TokenSymbol::<T>::insert(netuid, symbol.clone());

            Self::deposit_event(Event::SymbolUpdated { netuid, symbol });
            Ok(())
        }

        /// Used to commit timelock encrypted commit-reveal weight values to later be revealed.
        ///
        /// # Arguments
        /// * `origin`: The committing hotkey.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `commit`: The encrypted compressed commit.
        ///     The steps for this are:
        ///     1. Instantiate [`WeightsTlockPayload`]
        ///     2. Serialize it using the `parity_scale_codec::Encode` trait
        ///     3. Encrypt it following the steps (here)[https://github.com/ideal-lab5/tle/blob/f8e6019f0fb02c380ebfa6b30efb61786dede07b/timelock/src/tlock.rs#L283-L336]
        ///        to produce a [`TLECiphertext<TinyBLS381>`] type.
        ///     4. Serialize and compress using the `ark-serialize` `CanonicalSerialize` trait.
        ///
        /// * `reveal_round`: The drand reveal round which will be avaliable during epoch `n+1` from the current
        ///      epoch.
        ///
        /// * `commit_reveal_version`: The client (bittensor-drand) version.
        #[pallet::call_index(113)]
        #[pallet::weight((Pallet::<T>::timelock_weight_for_mode(*netuid, <T as crate::pallet::Config>::WeightInfo::commit_timelocked_weights(), <T as crate::pallet::Config>::WeightInfo::commit_timelocked_weights_null()), DispatchClass::Normal, Pays::No))]
        pub fn commit_timelocked_weights(
            origin: OriginFor<T>,
            netuid: NetUid,
            commit: BoundedVec<u8, ConstU32<MAX_CRV3_COMMIT_SIZE_BYTES>>,
            reveal_round: u64,
            commit_reveal_version: u16,
        ) -> DispatchResult {
            Self::do_commit_timelocked_weights(
                origin,
                netuid,
                commit,
                reveal_round,
                commit_reveal_version,
            )
        }

        /// Set the autostake destination hotkey for a coldkey.
        ///
        /// The caller selects a hotkey where all future rewards
        /// will be automatically staked.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        ///
        /// * `hotkey`: The hotkey account to designate as the autostake destination.
        #[pallet::call_index(114)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::set_coldkey_auto_stake_hotkey())]
        pub fn set_coldkey_auto_stake_hotkey(
            origin: OriginFor<T>,
            netuid: NetUid,
            hotkey: T::AccountId,
        ) -> DispatchResult {
            let coldkey = ensure_signed(origin)?;
            ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);
            ensure!(
                Uids::<T>::contains_key(netuid, &hotkey),
                Error::<T>::HotKeyNotRegisteredInSubNet
            );

            Self::ensure_staking_hotkeys_can_grow(&coldkey, &hotkey)?;

            let current_hotkey = AutoStakeDestination::<T>::get(coldkey.clone(), netuid);
            if let Some(current_hotkey) = &current_hotkey {
                ensure!(
                    *current_hotkey != hotkey,
                    Error::<T>::SameAutoStakeHotkeyAlreadySet
                );

                // Remove the coldkey from the old hotkey (if present)
                AutoStakeDestinationColdkeys::<T>::mutate(current_hotkey.clone(), netuid, |v| {
                    v.retain(|c| c != &coldkey);
                });
            }

            // Add the coldkey to the new hotkey (if not already present)
            StakingHotkeys::<T>::mutate(&coldkey, |hotkeys| {
                if !hotkeys.contains(&hotkey) {
                    hotkeys.push(hotkey.clone());
                }
            });
            AutoStakeDestination::<T>::insert(coldkey.clone(), netuid, hotkey.clone());
            AutoStakeDestinationColdkeys::<T>::mutate(hotkey.clone(), netuid, |v| {
                if !v.contains(&coldkey) {
                    v.push(coldkey.clone());
                }
            });
            if let Some(old_hotkey) = current_hotkey {
                Self::maybe_remove_staking_hotkey(&old_hotkey, &coldkey);
            }

            Self::deposit_event(Event::AutoStakeDestinationSet {
                coldkey,
                netuid,
                hotkey,
            });

            Ok(())
        }

        /// Used to commit timelock encrypted commit-reveal weight values to later be revealed for
        /// a mechanism.
        ///
        /// # Arguments
        /// * `origin`: The committing hotkey.
        ///
        /// * `netuid`: The u16 network identifier.
        ///
        /// * `mecid`: The u8 mechanism identifier.
        ///
        /// * `commit`: The encrypted compressed commit.
        ///     The steps for this are:
        ///     1. Instantiate [`WeightsTlockPayload`]
        ///     2. Serialize it using the `parity_scale_codec::Encode` trait
        ///     3. Encrypt it following the steps (here)[https://github.com/ideal-lab5/tle/blob/f8e6019f0fb02c380ebfa6b30efb61786dede07b/timelock/src/tlock.rs#L283-L336]
        ///        to produce a [`TLECiphertext<TinyBLS381>`] type.
        ///     4. Serialize and compress using the `ark-serialize` `CanonicalSerialize` trait.
        ///
        /// * `reveal_round`: The drand reveal round which will be avaliable during epoch `n+1` from the current
        ///      epoch.
        ///
        /// * `commit_reveal_version`: The client (bittensor-drand) version.
        #[pallet::call_index(118)]
        #[pallet::weight((Pallet::<T>::timelock_weight_for_mode(*netuid, <T as Config>::WeightInfo::commit_timelocked_mechanism_weights(), <T as Config>::WeightInfo::commit_timelocked_mechanism_weights_null()), DispatchClass::Normal, Pays::No))]
        pub fn commit_timelocked_mechanism_weights(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            commit: BoundedVec<u8, ConstU32<MAX_CRV3_COMMIT_SIZE_BYTES>>,
            reveal_round: u64,
            commit_reveal_version: u16,
        ) -> DispatchResult {
            Self::do_commit_timelocked_mechanism_weights(
                origin,
                netuid,
                mecid,
                commit,
                reveal_round,
                commit_reveal_version,
            )
        }

        /// Remove a subnetwork
        /// The caller must be root
        #[pallet::call_index(120)]
        #[pallet::weight(<T as Config>::WeightInfo::root_dissolve_network())]
        pub fn root_dissolve_network(origin: OriginFor<T>, netuid: NetUid) -> DispatchResult {
            ensure_root(origin)?;
            Self::ensure_beta_basket_seed_idle()?;
            Self::do_dissolve_network(netuid)
        }

        /// Claims the root emissions for a coldkey across every validator it root-stakes to.
        ///
        /// Redemption is fund-level: for each validator, the staker's accrued entitlement is
        /// paid as their pro-rata fraction of the basket's full-liquidation NAV and staked on
        /// root. The corresponding alpha fraction is sold; any concavity surplus over the
        /// NAV-priced entitlement remains in the basket as root TAO for the other holders. The
        /// `subnets` argument is retained for call-data compatibility with pre-basket clients;
        /// it is ignored — baskets have no per-subnet claim selection.
        ///
        /// Prefer [`Pallet::claim_root_with_hotkey`] to claim a single validator.
        ///
        /// Dust rows are not sold (see [`Pallet::claim_root_with_hotkey`]); the claimant's
        /// slice of them stays in the fund. A claim that is admitted and then fails is
        /// charged the work it did, not the declared envelope; a claim refused at admission
        /// keeps the envelope.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        /// * `subnets`: Ignored. Kept so old clients' encoded call data still decodes.
        ///
        /// # Events
        /// * `RootClaimed`: On successfully claiming the root emissions for a coldkey.
        /// * `BasketClaimDustSkipped`: Per fund whose dust rows were left unsold.
        ///
        /// # Errors
        /// * `RootClaimTooHeavy`: More hotkeys or fund rows than one claim may walk.
        #[pallet::call_index(121)]
        #[pallet::weight(
            Pallet::<T>::root_claim_declared_weight()
        )]
        pub fn claim_root(
            origin: OriginFor<T>,
            subnets: BTreeSet<NetUid>,
        ) -> DispatchResultWithPostInfo {
            let coldkey: T::AccountId = ensure_signed(origin)?;
            let _ = subnets; // ignored: basket claims are fund-level, not per-subnet

            let staking_hotkeys = StakingHotkeys::<T>::get(&coldkey);
            let staking_count = u32::try_from(staking_hotkeys.len()).unwrap_or(u32::MAX);
            let credit_count = HotkeySwapBasketCredits::<T>::iter_key_prefix(&coldkey)
                .take(
                    Self::root_claim_declared_work()
                        .saturating_sub(staking_count)
                        .saturating_add(1) as usize,
                )
                .count() as u32;
            let selection_scanned = staking_count.saturating_add(credit_count);
            // Admission failures keep the declared envelope: the admission scan's cost is
            // not precisely metered, so refunding it could under-charge. Only a claim that
            // was admitted and then failed is billed for the work it actually did.
            ensure!(
                selection_scanned <= Self::root_claim_declared_work(),
                Error::<T>::RootClaimTooHeavy
            );
            let hotkeys = Self::root_claim_hotkeys(&coldkey, staking_hotkeys);
            ensure!(
                Self::root_claim_fits_declared_budget(&hotkeys),
                Error::<T>::RootClaimTooHeavy
            );
            let hotkey_count = hotkeys.len() as u32;
            let admitted = Self::root_claim_admission_weight(
                selection_scanned.saturating_add(Self::root_claim_declared_work()),
            );
            let outcome = Self::do_root_claim_tracked(coldkey.clone(), hotkeys).map_err(
                |(done, error)| {
                    Self::fail_with_weight(
                        error,
                        Self::root_claim_actual_weight(hotkey_count, selection_scanned, &done)
                            .saturating_add(admitted),
                    )
                },
            )?;
            Self::maybe_add_coldkey_index(&coldkey);

            let weight = Self::root_claim_actual_weight(hotkey_count, selection_scanned, &outcome);
            Ok((Some(weight), Pays::Yes).into())
        }

        /// Claims the root emissions for a coldkey on one validator hotkey.
        ///
        /// Redemption is fund-level for that validator: the staker's accrued entitlement is
        /// paid as their pro-rata fraction of the basket's full-liquidation NAV and staked on
        /// root. The corresponding alpha fraction is sold; any concavity surplus over the
        /// NAV-priced entitlement remains in the basket as root TAO for the other holders.
        /// Other validators' accrued yield is left untouched.
        ///
        /// Dust rows are not sold: a fund row worth less than
        /// `min(BasketClaimRowDustCapTao, BasketClaimRowDustBps × anchored NAV)`, or one
        /// whose slice for this claimant is worth less than `BasketClaimSliceDustTao`, is
        /// skipped when that slice is also worth at most `BasketClaimForfeitCapTao` (all at
        /// the anchored mark, which decides dust only). The claim burns the full
        /// entitlement, so the claimant's slice of a skipped row — never more than the cap
        /// at the anchored mark — is left to the remaining holders (`BasketClaimDustSkipped`
        /// reports it). A claim
        /// that is admitted and then fails is charged the work it did, not the declared
        /// envelope; a claim refused at admission keeps the envelope.
        ///
        /// The declared weight follows the fund: it is sized from the validator's stored
        /// basket rows and queued dividend credits
        /// ([`Pallet::root_claim_hotkey_declared_weight_for`]), up to a fund of
        /// [`crate::MAX_ROOT_CLAIM_HOTKEY_WORK`] claim units. A batch or proxy computes it
        /// before any inner call runs, so a claim is refused when a `swap_basket` buy or a
        /// hotkey swap gave the same fund a new row earlier in the same transaction. Send
        /// that claim in a later transaction.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        /// * `hotkey`: The validator whose basket entitlement to redeem.
        ///
        /// # Events
        /// * `RootClaimed`: On successfully claiming the root emissions for this coldkey+hotkey.
        /// * `BasketClaimDustSkipped`: When the claim left dust rows unsold.
        ///
        /// # Errors
        /// * `RootClaimTooHeavy`: The fund has more rows (stored, or to be opened by queued
        ///   credits) than one claim may walk, or it got a new row from a trade or a hotkey
        ///   swap earlier in the same transaction.
        #[pallet::call_index(148)]
        #[pallet::weight(
            Pallet::<T>::root_claim_hotkey_declared_weight_for(&hotkey)
        )]
        pub fn claim_root_with_hotkey(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
        ) -> DispatchResultWithPostInfo {
            let coldkey: T::AccountId = ensure_signed(origin)?;
            // Admission failures keep the declared envelope (see `claim_root`).
            // The declaration was sized before this transaction ran. It does not cover a
            // row that a trade or a hotkey swap added to the fund since then.
            ensure!(
                !Self::basket_rows_opened_in_current_transaction(&hotkey),
                Error::<T>::RootClaimTooHeavy
            );
            // The count of the fund that sized the declaration. A fund above the limit
            // has none.
            let Some(work) = Self::root_claim_hotkey_work(&hotkey) else {
                return Err(Error::<T>::RootClaimTooHeavy.into());
            };

            // The counts of the fund are work of this call, also when the claim fails.
            // The work counters of the claim do not count them.
            let sizing = Self::root_claim_hotkey_sizing_weight(work.rows, work.queued);
            let admitted =
                Self::root_claim_admission_weight(Self::root_claim_hotkey_declared_work())
                    .max(sizing);
            // The claim starts with the settlement of the claimant's deferred-dividend
            // debts. The work counters of the claim do not count it.
            let settlement =
                Self::root_claim_debt_settlement_weight(Self::root_claim_debts(&hotkey, &coldkey));
            let outcome = Self::do_root_claim_tracked(coldkey.clone(), vec![hotkey]).map_err(
                |(done, error)| {
                    Self::fail_with_weight(
                        error,
                        Self::root_claim_actual_weight(1, 0, &done)
                            .saturating_add(admitted)
                            .saturating_add(settlement),
                    )
                },
            )?;
            Self::maybe_add_coldkey_index(&coldkey);

            let weight = Self::root_claim_actual_weight(1, 0, &outcome)
                .saturating_add(settlement)
                .saturating_add(sizing);
            Ok((Some(weight), Pays::Yes).into())
        }

        /// Stakes TAO from the caller's balance directly into a validator's basket.
        ///
        /// The TAO enters by the fund's current holdings: it is split pro-rata across
        /// every holding by realizable value and buys each one, so the deposit acquires
        /// the exposure the fund already has and stays symmetric with claims (which
        /// redeem pro-rata of every holding). A deposit into a fund with no holdings is
        /// held as the fund's root (TAO cash) slot. Inflows never change a fund's
        /// composition; only the validator's [`Pallet::swap_basket`] trades do. The
        /// caller is credited a fund entitlement at the fund's pre-buy realizable NAV,
        /// priced against the realizable value the deposit added — the depositor bears
        /// their own entry slippage and swap fees.
        /// The credited entitlement is redeemable through
        /// [`Pallet::claim_root_with_hotkey`] (or coldkey-wide [`Pallet::claim_root`]);
        /// it does not require or affect root stake, and it does not change any
        /// staker's dividend accrual.
        ///
        /// # Arguments
        /// * `origin`: The signature of the caller's coldkey.
        /// * `hotkey`: The root-registered validator whose basket to deposit into.
        /// * `amount_staked`: TAO to take from the caller's balance and deploy.
        ///
        /// # Events
        /// * `BasketStakedIn`: On success, with the TAO taken, the realizable value added,
        ///   and the entitlement credited.
        ///
        /// # Errors
        /// * `HotKeyAccountNotExists`: The hotkey is not a registered account.
        /// * `HotKeyNotRegisteredInSubNet`: The hotkey is not registered on root.
        /// * `AmountTooLow`: Below the minimum stake, the deposit's realizable value
        ///   rounds to zero entitlement, or a holding cannot be priced (or would receive
        ///   a zero-TAO slice) so the deposit cannot buy every position its shares claim.
        /// * `NotEnoughBalanceToStake`: The caller cannot cover `amount_staked`.
        #[pallet::call_index(147)]
        // Declared weight is a cap sized for 256 mirrored holdings as deployment slots
        // (each slot costs a balance transfer + swap + escrow write; each holding two NAV
        // sim-swap valuations plus a quantity-coverage lookup) plus a hotkey-specific pending
        // dividend settlement allowance; actual weight is computed from real slot, holding,
        // and flush counts and refunded post-dispatch, mirroring `claim_root`.
        #[pallet::weight((Pallet::<T>::stake_into_basket_declared_weight_for(&hotkey), DispatchClass::Normal, Pays::Yes))]
        pub fn stake_into_basket(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            amount_staked: TaoBalance,
        ) -> DispatchResultWithPostInfo {
            let coldkey: T::AccountId = ensure_signed(origin)?;
            let weight = Self::do_stake_into_basket_tracked(coldkey, hotkey, amount_staked)
                .map_err(|(done, error)| Self::fail_with_weight(error, done))?;
            Ok((Some(weight), Pays::Yes).into())
        }

        /// --- Rebalances a root validator's beta basket: sells `amount` of the fund's
        /// `origin_netuid` holding for TAO and buys `destination_netuid` with it. Either
        /// side may be root (netuid 0), the fund's TAO cash slot. Fund shares and staker
        /// entitlements are unchanged; only the fund's composition moves.
        ///
        /// Guardrails: each AMM leg must fill fully within the configured
        /// `BasketTradeMaxSlippageBps` of its `BasketTradePriceReference` (5% from spot by
        /// default; legacy strictest-of-EMAs-and-spot is available); the TAO through the
        /// middle is taken from the fund's turnover bucket (`BasketDailyTurnoverCap` of NAV,
        /// refilling over `BasketTradeRefillBlocks`); the destination holding may not
        /// end above `BasketLiquidityCap` of the destination pool's alpha reserve, nor above
        /// `BasketConcentrationCap` of NAV. Trading must be enabled network-wide and not frozen for
        /// the hotkey by governance. On top of the protocol band the caller may set its own
        /// floor: the buy leg must credit at least `min_amount_out` or the trade rolls back.
        ///
        /// # Arguments
        /// * `origin`: Signed by the coldkey that owns `hotkey` (or its `BasketTrading` proxy).
        /// * `hotkey`: The root-registered validator whose basket to rebalance.
        /// * `origin_netuid`: Subnet to sell out of (root = the TAO slot).
        /// * `destination_netuid`: Subnet to buy into (root = the TAO slot).
        /// * `amount`: Alpha of `origin_netuid` to sell (TAO at 1:1 when origin is root).
        /// * `min_amount_out`: Least amount the buy leg must credit to the destination
        ///   holding, in `destination_netuid` alpha (rao of TAO when the destination is
        ///   root), after fees. `0` sets no floor; the configured protocol band still applies.
        ///
        /// # Events
        /// * `BasketSwapped`: On success, with the amounts on both legs.
        ///
        /// # Errors
        /// * `BasketTradingDisabled`, `BasketTradingFrozen`: Gated off.
        /// * `BasketSameSubnet`: Origin equals destination.
        /// * `NonAssociatedColdKey`: Caller does not own `hotkey`.
        /// * `HotKeyNotRegisteredInSubNet`: `hotkey` is not on root.
        /// * `NotEnoughStakeToWithdraw`: The fund holds less than `amount` on origin.
        /// * `SlippageTooHigh`: A leg could not fill within the configured price band.
        /// * `BasketMinOutNotMet`: The buy leg credited less than `min_amount_out`.
        /// * `BasketTurnoverBudgetExceeded`: The trade exceeds what the fund's turnover bucket holds.
        /// * `BasketLiquidityCapExceeded`: The destination holding would exceed the liquidity cap.
        /// * `BasketConcentrationCapExceeded`: The destination would exceed the concentration cap.
        #[pallet::call_index(150)]
        // Declared weight is a cap sized for 256 holdings (one NAV sim-swap sweep, two
        // post-trade re-quotes, and two AMM legs) plus a hotkey-specific pending dividend
        // settlement allowance; actual weight is computed from the real holding count and
        // flush work and refunded post-dispatch, mirroring `stake_into_basket` / `claim_root`.
        #[pallet::weight((Pallet::<T>::swap_basket_declared_weight_for(&hotkey), DispatchClass::Normal, Pays::Yes))]
        pub fn swap_basket(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            origin_netuid: NetUid,
            destination_netuid: NetUid,
            amount: AlphaBalance,
            min_amount_out: u64,
        ) -> DispatchResultWithPostInfo {
            let coldkey: T::AccountId = ensure_signed(origin)?;
            let weight = Self::do_swap_basket_tracked(
                coldkey,
                hotkey,
                origin_netuid,
                destination_netuid,
                amount.to_u64(),
                min_amount_out,
            )
            .map_err(|(done, error)| Self::fail_with_weight(error, done))?;
            Ok((Some(weight), Pays::Yes).into())
        }

        /// Rebalance several legs of one validator basket atomically.
        ///
        /// Pending dividend deposits are flushed once and the basket is valued once. Each
        /// leg then applies the same ownership, availability, slippage, turnover, liquidity,
        /// concentration, and caller-floor checks as [`Pallet::swap_basket`]. A failed leg
        /// rolls back every trade leg in this call; the preceding dividend flush remains
        /// settled, matching the failure behavior of the single-leg call.
        ///
        /// Each tuple is `(origin_netuid, destination_netuid, amount, min_amount_out)`.
        #[pallet::call_index(151)]
        #[pallet::weight((Pallet::<T>::swap_basket_many_declared_weight_for(&hotkey, legs.len() as u32), DispatchClass::Normal, Pays::Yes))]
        pub fn swap_basket_many(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            legs: BoundedVec<(NetUid, NetUid, AlphaBalance, u64), ConstU32<MAX_BASKET_SWAP_LEGS>>,
        ) -> DispatchResultWithPostInfo {
            let coldkey: T::AccountId = ensure_signed(origin)?;
            let weight = Self::do_swap_basket_many_tracked(coldkey, hotkey, legs.as_slice())
                .map_err(|(done, error)| Self::fail_with_weight(error, done))?;
            Ok((Some(weight), Pays::Yes).into())
        }

        // Call indices 122 (`set_root_claim_type`) and 123 (`sudo_set_num_root_claims`) are
        // retired: basket redemption is always a full swap to root TAO (no per-coldkey claim
        // type), and there is no auto-claim scheduler to configure. Do not reuse these indices.

        /// --- Sets the root claim dust threshold (sudo). Basket redemption is fund-level, so
        /// only the `NetUid::ROOT` entry is meaningful; other netuids are rejected.
        #[pallet::call_index(124)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::sudo_set_root_claim_threshold())]
        pub fn sudo_set_root_claim_threshold(
            origin: OriginFor<T>,
            netuid: NetUid,
            new_value: u64,
        ) -> DispatchResult {
            Self::ensure_subnet_owner_or_root(origin, netuid)?;

            // Claims only ever consult the ROOT entry; accepting other netuids would silently
            // store an inert value.
            ensure!(netuid.is_root(), Error::<T>::InvalidRootClaimThreshold);

            ensure!(
                new_value <= I96F32::from(MAX_ROOT_CLAIM_THRESHOLD),
                Error::<T>::InvalidRootClaimThreshold
            );

            RootClaimableThreshold::<T>::set(netuid, new_value.into());

            Ok(())
        }

        /// Announced coldkey swaps are closed to new announcements.
        ///
        /// # Note
        /// This function is deprecated; please migrate to `swap_coldkey`. Announcements
        /// made before it closed can still be executed, disputed or cleared.
        #[pallet::call_index(125)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::announce_coldkey_swap())]
        #[deprecated(note = "Deprecated, please migrate to `swap_coldkey`")]
        pub fn announce_coldkey_swap(
            _origin: OriginFor<T>,
            _new_coldkey_hash: T::Hash,
        ) -> DispatchResult {
            Err(Error::<T>::Deprecated.into())
        }

        /// Announced coldkey swaps are closed to new announcements.
        ///
        /// # Note
        /// This function is deprecated; please migrate to `swap_coldkey`. Announcements
        /// made before it closed can still be executed, disputed or cleared.
        #[pallet::call_index(155)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::announce_coldkey_swap_v2())]
        #[deprecated(note = "Deprecated, please migrate to `swap_coldkey`")]
        pub fn announce_coldkey_swap_v2(
            _origin: OriginFor<T>,
            _new_coldkey: T::AccountId,
        ) -> DispatchResult {
            Err(Error::<T>::Deprecated.into())
        }

        /// Performs a coldkey swap if an announcement has been made.
        ///
        /// The dispatch origin of this call must be the original coldkey that made the announcement.
        ///
        /// * `new_coldkey`: The new coldkey to swap to. It must match the legacy
        ///   destination hash or the V2 destination-and-policy commitment.
        ///
        /// The `ColdkeySwapped` event is emitted on successful swap.
        #[pallet::call_index(126)]
        #[pallet::weight((Pallet::<T>::swap_coldkey_announced_declared_weight(), DispatchClass::Normal, Pays::Yes))]
        pub fn swap_coldkey_announced(
            origin: OriginFor<T>,
            new_coldkey: T::AccountId,
        ) -> DispatchResultWithPostInfo {
            let who = ensure_signed(origin)?;

            // Announcement checks read the announcement and, for V2, its policy
            // snapshot plus the live reservation; charge those plus the benchmarked
            // base, not the envelope of `MAX_COLDKEY_SWAP_POSITIONS` stake transfers.
            let base = <T as crate::pallet::Config>::WeightInfo::swap_coldkey_announced();
            let announcement_read = T::DbWeight::get().reads(1);
            let initial_precheck = base.saturating_add(announcement_read);
            // Keep a paid announcement until the swap commits, including when
            // the destination's lock mode changed after announcement.
            let (when, new_coldkey_hash) =
                ColdkeySwapAnnouncements::<T>::get(who.clone()).ok_or(Self::fail_with_weight(
                    Error::<T>::ColdkeySwapAnnouncementNotFound,
                    initial_precheck,
                ))?;

            let legacy_hash_matches = new_coldkey_hash == T::Hashing::hash_of(&new_coldkey);
            let snapshot_read = if legacy_hash_matches {
                Weight::zero()
            } else {
                T::DbWeight::get().reads(5)
            };
            let precheck = initial_precheck.saturating_add(snapshot_read);
            let policy_import_mode = if legacy_hash_matches {
                ColdkeySwapPolicyImportMode::CurrentDestination
            } else {
                Self::coldkey_swap_v2_policy_snapshot(&who, &new_coldkey, &new_coldkey_hash, when)
                    .ok_or(Self::fail_with_weight(
                    Error::<T>::AnnouncedColdkeyHashDoesNotMatch,
                    precheck,
                ))?
            };

            let now = <frame_system::Pallet<T>>::block_number();
            ensure!(
                now >= when,
                Self::fail_with_weight(Error::<T>::ColdkeySwapTooEarly, precheck)
            );

            let work = Self::do_announced_coldkey_swap(
                &who,
                &new_coldkey,
                policy_import_mode,
                !legacy_hash_matches,
            )
            .map_err(|(done, error)| {
                Self::fail_with_weight(
                    error,
                    base.saturating_add(snapshot_read).saturating_add(done),
                )
            })?;

            // A self-swap must not release a root-imposed recovery lock.
            if who != new_coldkey {
                ColdkeySwapDisputes::<T>::remove(&who);
            }
            Self::release_coldkey_swap_destination_reservation(&who);
            ColdkeySwapAnnouncements::<T>::remove(&who);
            Self::set_coldkey_swap_v2_policy_snapshot(&who, None);

            Ok((
                Some(
                    Self::swap_coldkey_announced_actual_weight(work).saturating_add(snapshot_read),
                ),
                Pays::Yes,
            )
                .into())
        }

        /// Dispute a coldkey swap.
        ///
        /// This will prevent any further actions on the coldkey swap
        /// until triumvirate step in to resolve the issue.
        ///
        /// * `coldkey`: The coldkey to dispute the swap for.
        ///
        #[pallet::call_index(127)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::dispute_coldkey_swap())]
        pub fn dispute_coldkey_swap(origin: OriginFor<T>) -> DispatchResult {
            let coldkey = ensure_signed(origin)?;

            ensure!(
                ColdkeySwapAnnouncements::<T>::contains_key(&coldkey),
                Error::<T>::ColdkeySwapAnnouncementNotFound
            );
            ensure!(
                !ColdkeySwapDisputes::<T>::get(&coldkey).is_some_and(|when| !when.is_zero()),
                Error::<T>::ColdkeySwapAlreadyDisputed
            );

            let now = <frame_system::Pallet<T>>::block_number();
            // Zero is reserved for a root reset that retains the recovery lock.
            ColdkeySwapDisputes::<T>::insert(&coldkey, now.max(1u32.into()));

            Self::deposit_event(Event::ColdkeySwapDisputed { coldkey });
            Ok(())
        }

        /// Reset a coldkey swap by clearing the announcement and dispute status.
        ///
        /// The dispatch origin of this call must be root.
        ///
        /// * `coldkey`: The coldkey to reset the swap for.
        ///
        #[pallet::call_index(128)]
        #[pallet::weight(
            <T as crate::pallet::Config>::WeightInfo::reset_coldkey_swap()
                .saturating_add(Pallet::<T>::coldkey_swap_reservation_release_weight())
                .saturating_add(T::DbWeight::get().writes(2))
        )]
        pub fn reset_coldkey_swap(origin: OriginFor<T>, coldkey: T::AccountId) -> DispatchResult {
            ensure_root(origin)?;

            Self::release_coldkey_swap_destination_reservation(&coldkey);
            ColdkeySwapAnnouncements::<T>::remove(&coldkey);
            Self::set_coldkey_swap_v2_policy_snapshot(&coldkey, None);
            ColdkeySwapDisputes::<T>::remove(&coldkey);

            Self::deposit_event(Event::ColdkeySwapReset { who: coldkey });
            Ok(())
        }

        /// Reset a coldkey swap while retaining its recovery lock.
        ///
        /// Clears the announcement and active dispute. New announcements are closed, so the
        /// coldkey can only submit encrypted transactions and remove its own proxy announcements
        /// until a full reset. Uses the existing dispute entry with block zero.
        ///
        /// The dispatch origin of this call must be root.
        ///
        /// * `coldkey`: The coldkey to reset the swap for while keeping it locked.
        #[pallet::call_index(156)]
        #[pallet::weight(
            <T as crate::pallet::Config>::WeightInfo::reset_coldkey_swap_keep_locked()
                .saturating_add(Pallet::<T>::coldkey_swap_reservation_release_weight())
                .saturating_add(T::DbWeight::get().writes(2))
        )]
        pub fn reset_coldkey_swap_keep_locked(
            origin: OriginFor<T>,
            coldkey: T::AccountId,
        ) -> DispatchResult {
            ensure_root(origin)?;

            Self::release_coldkey_swap_destination_reservation(&coldkey);
            ColdkeySwapAnnouncements::<T>::remove(&coldkey);
            Self::set_coldkey_swap_v2_policy_snapshot(&coldkey, None);
            ColdkeySwapDisputes::<T>::insert(&coldkey, BlockNumberFor::<T>::zero());

            Self::deposit_event(Event::ColdkeySwapReset { who: coldkey });
            Ok(())
        }

        /// Enables voting power tracking for a subnet.
        ///
        /// This function can be called by the subnet owner or root.
        /// When enabled, voting power EMA is updated every epoch for all validators.
        /// Voting power starts at 0 and increases over epochs.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, must be subnet owner or root.
        /// * `netuid`: The subnet to enable voting power tracking for.
        ///
        /// # Errors
        /// * `SubnetNotExist`: If the subnet does not exist.
        /// * `NotSubnetOwner`: If the caller is not the subnet owner or root.
        #[pallet::call_index(129)]
        #[pallet::weight(<T as Config>::WeightInfo::enable_voting_power_tracking())]
        pub fn enable_voting_power_tracking(
            origin: OriginFor<T>,
            netuid: NetUid,
        ) -> DispatchResult {
            Self::ensure_subnet_owner_or_root(origin, netuid)?;
            Self::do_enable_voting_power_tracking(netuid)
        }

        /// Schedules disabling of voting power tracking for a subnet.
        ///
        /// This function can be called by the subnet owner or root.
        /// Voting power tracking will continue for 14 days (grace period) after this call,
        /// then automatically disable and clear all VotingPower entries for the subnet.
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, must be subnet owner or root.
        /// * `netuid`: The subnet to schedule disabling voting power tracking for.
        ///
        /// # Errors
        /// * `SubnetNotExist`: If the subnet does not exist.
        /// * `NotSubnetOwner`: If the caller is not the subnet owner or root.
        /// * `VotingPowerTrackingNotEnabled`: If voting power tracking is not enabled.
        #[pallet::call_index(130)]
        #[pallet::weight(<T as Config>::WeightInfo::disable_voting_power_tracking())]
        pub fn disable_voting_power_tracking(
            origin: OriginFor<T>,
            netuid: NetUid,
        ) -> DispatchResult {
            Self::ensure_subnet_owner_or_root(origin, netuid)?;
            Self::do_disable_voting_power_tracking(netuid)
        }

        /// Sets the EMA alpha value for voting power calculation on a subnet.
        ///
        /// This function can only be called by root (sudo).
        /// Higher alpha = faster response to stake changes.
        /// Alpha is stored as u64 with 18 decimal precision (1.0 = 10^18).
        ///
        /// # Arguments
        /// * `origin`: The origin of the call, must be root.
        /// * `netuid`: The subnet to set the alpha for.
        /// * `alpha`: The new alpha value (u64 with 18 decimal precision).
        ///
        /// # Errors
        /// * `BadOrigin`: If the origin is not root.
        /// * `SubnetNotExist`: If the subnet does not exist.
        /// * `InvalidVotingPowerEmaAlpha`: If alpha is greater than 10^18 (1.0).
        #[pallet::call_index(131)]
        #[pallet::weight(<T as Config>::WeightInfo::sudo_set_voting_power_ema_alpha())]
        pub fn sudo_set_voting_power_ema_alpha(
            origin: OriginFor<T>,
            netuid: NetUid,
            alpha: u64,
        ) -> DispatchResult {
            ensure_root(origin)?;
            Self::do_set_voting_power_ema_alpha(netuid, alpha)
        }

        /// The extrinsic is a combination of add_stake(add_stake_limit) and burn_alpha. We buy
        /// alpha token first and immediately burn the acquired amount of alpha (aka Subnet buyback).
        #[pallet::call_index(132)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::add_stake_burn())]
        pub fn add_stake_burn(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            amount: TaoBalance,
            limit: Option<TaoBalance>,
        ) -> DispatchResult {
            Self::do_add_stake_burn(origin, hotkey, netuid, amount, limit)
        }

        /// Atomically stakes TAO onto `hotkey` on a non-root subnet (with optional price limit
        /// and partial fill) and locks 100% of the newly bought alpha under the existing
        /// conviction lock system, earning `FlowLockBonusBps` on the actual TAO swapped.
        #[pallet::call_index(180)]
        #[pallet::weight(
            <T as crate::pallet::Config>::WeightInfo::add_stake_and_lock()
                .saturating_add(Pallet::<T>::staking_hotkeys_walk_bound())
        )]
        pub fn add_stake_and_lock(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            amount_staked: TaoBalance,
            limit_price: Option<TaoBalance>,
            allow_partial: bool,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            let result = Self::do_add_stake_and_lock(
                origin,
                hotkey,
                netuid,
                amount_staked,
                limit_price,
                allow_partial,
            );
            Self::with_actual_weight(
                result,
                <T as crate::pallet::Config>::WeightInfo::add_stake_and_lock()
                    .saturating_add(Self::staking_hotkeys_walk_actual(&coldkey)),
            )
        }

        /// Clears a coldkey swap announcement after the reannouncement delay if
        /// it has not been disputed.
        ///
        /// The `ColdkeySwapCleared` event is emitted on successful clear.
        #[pallet::call_index(133)]
        #[pallet::weight(
            <T as crate::pallet::Config>::WeightInfo::clear_coldkey_swap_announcement()
                .saturating_add(Pallet::<T>::coldkey_swap_reservation_release_weight())
                .saturating_add(T::DbWeight::get().writes(2))
        )]
        pub fn clear_coldkey_swap_announcement(origin: OriginFor<T>) -> DispatchResult {
            let who = ensure_signed(origin)?;
            let now = <frame_system::Pallet<T>>::block_number();

            let Some((when, _)) = ColdkeySwapAnnouncements::<T>::get(who.clone()) else {
                return Err(Error::<T>::ColdkeySwapAnnouncementNotFound.into());
            };
            let delay = ColdkeySwapReannouncementDelay::<T>::get();
            let min_when = when.saturating_add(delay);
            ensure!(now >= min_when, Error::<T>::ColdkeySwapClearTooEarly);

            Self::release_coldkey_swap_destination_reservation(&who);
            ColdkeySwapAnnouncements::<T>::remove(&who);
            Self::set_coldkey_swap_v2_policy_snapshot(&who, None);

            Self::deposit_event(Event::ColdkeySwapCleared { who });
            Ok(())
        }

        /// Destination-authorized release of a coldkey-swap destination reservation.
        ///
        /// V2 announce takes the destination in cleartext and exclusively reserves it.
        /// The reserved account can free that hold so a third party cannot squat
        /// someone else's coldkey indefinitely. Reservations also expire after
        /// `when + ColdkeySwapReannouncementDelay`.
        #[pallet::call_index(154)]
        #[pallet::weight(
            <T as crate::pallet::Config>::WeightInfo::release_own_coldkey_swap_destination_reservation()
        )]
        pub fn release_own_coldkey_swap_destination_reservation(
            origin: OriginFor<T>,
        ) -> DispatchResult {
            let dest = ensure_signed(origin)?;
            Self::do_release_own_coldkey_swap_destination_reservation(&dest)?;
            Ok(())
        }

        /// User register a new subnetwork via burning token, but only if the
        /// on-chain burn price for this block is <= `limit_price`.
        ///
        /// `limit_price` is expressed in the same TaoCurrency/u64 units as `Burn`.
        #[pallet::call_index(134)]
        #[pallet::weight((<T as Config>::WeightInfo::register_limit().saturating_add(Pallet::<T>::hotkey_owner_policy_weight()), DispatchClass::Normal, Pays::Yes))]
        pub fn register_limit(
            origin: OriginFor<T>,
            netuid: NetUid,
            hotkey: T::AccountId,
            limit_price: u64,
        ) -> DispatchResultWithPostInfo {
            Self::do_register_limit_with_post_info(origin, netuid, hotkey, limit_price)
        }

        /// Allows a root validator to toggle auto parent delegation.
        /// When enabled (the default), the validator is childkeyed to
        /// subnet owners on new subnet registration and on this
        /// validator's own root registration.
        #[pallet::call_index(135)]
        #[pallet::weight((<T as crate::pallet::Config>::WeightInfo::set_auto_parent_delegation_enabled(), DispatchClass::Normal, Pays::Yes))]
        pub fn set_auto_parent_delegation_enabled(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            enabled: bool,
        ) -> DispatchResult {
            let coldkey = ensure_signed(origin)?;

            ensure!(
                Self::coldkey_owns_hotkey(&coldkey, &hotkey),
                Error::<T>::NonAssociatedColdKey
            );

            // Allowed before root registration so a validator can opt out
            // and then `root_register` without being auto-childkeyed.
            AutoParentDelegationEnabled::<T>::insert(&hotkey, enabled);

            Self::deposit_event(Event::AutoParentDelegationEnabledSet { hotkey, enabled });
            Ok(())
        }

        /// Locks stake on a subnet to a specific hotkey, building conviction over time.
        ///
        /// If no lock exists for (coldkey, subnet), a new one is created.
        /// If a lock exists, the destination hotkey must match the existing lock's hotkey.
        /// Top-up adds to the locked amount after rolling the lock state forward.
        ///
        /// # Arguments
        /// * `origin`: Must be signed by the coldkey.
        /// * `hotkey`: The hotkey to lock stake to.
        /// * `netuid`: The subnet on which to lock.
        /// * `amount`: The alpha amount to lock.
        #[pallet::call_index(136)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::lock_stake()
            .saturating_add(Pallet::<T>::lending_lock_change_weight())
            .saturating_add(Pallet::<T>::staking_hotkeys_walk_bound()))]
        pub fn lock_stake(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            amount: AlphaBalance,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin)?;
            let result = Self::do_lock_stake(&coldkey, netuid, &hotkey, amount);
            Self::with_actual_weight(
                result,
                <T as crate::pallet::Config>::WeightInfo::lock_stake()
                    .saturating_add(Pallet::<T>::lending_lock_change_weight())
                    .saturating_add(Self::staking_hotkeys_walk_actual(&coldkey)),
            )
        }

        /// Moves an existing lock for a coldkey on a subnet from one hotkey to another.
        ///
        /// The lock is rolled forward to the current block before switching the
        /// associated hotkey, preserving the decayed locked mass. The conviction is
        /// reset to zero.
        ///
        /// # Arguments
        /// * `origin`: Must be signed by the coldkey that owns the lock.
        /// * `destination_hotkey`: The hotkey the lock should target after the move.
        /// * `netuid`: The subnet on which the lock exists.
        /// # Errors
        /// * `Error::<T>::NoExistingLock`: If no lock exists for the given coldkey and subnet.
        #[pallet::call_index(137)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::move_lock()
            .saturating_add(Pallet::<T>::lending_lock_change_weight()))]
        pub fn move_lock(
            origin: OriginFor<T>,
            destination_hotkey: T::AccountId,
            netuid: NetUid,
        ) -> DispatchResult {
            let coldkey = ensure_signed(origin)?;
            Self::do_move_lock(&coldkey, &destination_hotkey, netuid)
        }

        /// Sets or clears the caller's perpetual lock flag for a subnet.
        ///
        /// Locks decay by default. When enabled, the caller's individual lock
        /// does not unlock through locked-mass decay. Passing `false` returns
        /// the caller's lock to normal decay.
        #[pallet::call_index(138)]
        #[pallet::weight(<T as Config>::WeightInfo::set_perpetual_lock()
            .saturating_add(Pallet::<T>::lending_lock_change_weight()))]
        pub fn set_perpetual_lock(
            origin: OriginFor<T>,
            netuid: NetUid,
            enabled: bool,
        ) -> DispatchResult {
            let coldkey = ensure_signed(origin)?;
            Self::do_set_perpetual_lock(&coldkey, netuid, enabled)
        }

        /// Deprecated compatibility entry point retained for call-index stability.
        /// This call charges a fee, returns success, and does not modify state.
        /// Use `AdminUtils::sudo_set_tempo` to change subnet tempo.
        #[deprecated(note = "Use `AdminUtils::sudo_set_tempo` instead")]
        #[pallet::call_index(139)]
        #[pallet::weight((
            <T as crate::pallet::Config>::WeightInfo::set_tempo(),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn set_tempo(_origin: OriginFor<T>, _netuid: NetUid, _tempo: u16) -> DispatchResult {
            Ok(())
        }

        /// Deprecated compatibility entry point retained for call-index stability.
        /// This call charges a fee, returns success, and does not modify state.
        /// Use `AdminUtils::sudo_set_activity_cutoff_factor` to change the factor.
        #[deprecated(note = "Use `AdminUtils::sudo_set_activity_cutoff_factor` instead")]
        #[pallet::call_index(140)]
        #[pallet::weight((
            <T as crate::pallet::Config>::WeightInfo::set_activity_cutoff_factor(),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn set_activity_cutoff_factor(
            _origin: OriginFor<T>,
            _netuid: NetUid,
            _factor_milli: u32,
        ) -> DispatchResult {
            Ok(())
        }

        /// Owner-side `trigger_epoch`. Schedules an epoch to fire after `AdminFreezeWindow`
        /// blocks. Rate-limited via the existing `OwnerHyperparamUpdate` pattern.
        #[pallet::call_index(141)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::trigger_epoch())]
        pub fn trigger_epoch(origin: OriginFor<T>, netuid: NetUid) -> DispatchResult {
            Self::do_trigger_epoch(origin, netuid)
        }

        /// Sets or clears whether the caller rejects incoming locked alpha payments.
        ///
        /// Coldkeys reject locked alpha by default. Passing `false` opts the
        /// caller into receiving locked alpha through stake transfers.
        #[pallet::call_index(142)]
        #[pallet::weight((<T as Config>::WeightInfo::set_reject_locked_alpha(), DispatchClass::Normal, Pays::Yes))]
        pub fn set_reject_locked_alpha(origin: OriginFor<T>, enabled: bool) -> DispatchResult {
            let coldkey = ensure_signed(origin)?;
            Self::set_accept_locked_alpha(&coldkey, !enabled);
            Self::deposit_event(Event::RejectLockedAlphaUpdated { coldkey, enabled });
            Ok(())
        }

        /// Opt out of staking-hotkey list growth caused by other accounts. Existing
        /// destinations and hotkeys owned by the recipient can still receive transfers.
        #[pallet::call_index(153)]
        #[pallet::weight((<T as Config>::WeightInfo::set_reject_staking_hotkey_growth(), DispatchClass::Normal, Pays::Yes))]
        pub fn set_reject_staking_hotkey_growth(
            origin: OriginFor<T>,
            enabled: bool,
        ) -> DispatchResult {
            let coldkey = ensure_signed(origin)?;
            AccountFlags::<T>::mutate_exists(&coldkey, |stored| {
                let flags = stored.unwrap_or_default();
                let flags = if enabled {
                    flags | crate::ACCOUNT_FLAGS_REJECT_STAKING_HOTKEY_GROWTH
                } else {
                    flags & !crate::ACCOUNT_FLAGS_REJECT_STAKING_HOTKEY_GROWTH
                };
                *stored = if flags == 0 { None } else { Some(flags) };
            });
            Self::deposit_event(Event::RejectStakingHotkeyGrowthUpdated { coldkey, enabled });
            Ok(())
        }

        /// Transfers a specified amount of stake from one coldkey to another, landing it
        /// on a different hotkey, optionally across subnets.
        ///
        /// This is `transfer_stake` generalized to a destination hotkey: it transfers
        /// ownership of the position and re-delegates it in one atomic call. Use
        /// `transfer_stake` when the hotkey stays the same, and `move_stake` when only
        /// the hotkey changes (ownership stays with the signing coldkey).
        ///
        /// # Arguments
        /// * `origin`: The origin of the transaction, which must be signed by the `origin_coldkey`.
        /// * `destination_coldkey`: The coldkey to which the stake is transferred.
        /// * `origin_hotkey`: The hotkey the stake currently sits on.
        /// * `destination_hotkey`: The hotkey the stake lands on.
        /// * `origin_netuid`: The network/subnet ID to move stake from.
        /// * `destination_netuid`: The network/subnet ID to move stake to (for cross-subnet transfer).
        /// * `alpha_amount`: The amount of stake to transfer. `AlphaBalance::MAX` means the
        ///   live origin position at execution.
        ///
        /// # Errors
        /// * `BadOrigin`: The transaction is not signed.
        /// * `SubnetNotExists`: Either `origin_netuid` or `destination_netuid` does not exist.
        /// * `SubtokenDisabled`: The subtoken is disabled on the origin or destination subnet.
        /// * `HotKeyAccountNotExists`: The `origin_hotkey` or `destination_hotkey` account does not exist.
        /// * `NotEnoughStakeToWithdraw`: The `(origin_coldkey, origin_hotkey, origin_netuid)` position has less stake than `alpha_amount`.
        /// * `InsufficientLiquidity`: The swap simulation on the origin subnet fails.
        /// * `AmountTooLow`: The TAO-equivalent of the transfer is below the minimum stake requirement.
        /// * `TransferDisallowed`: Transfers are disabled on the origin or destination subnet.
        /// * `StakeUnavailable`: The remaining stake would not cover the locked amount on the origin subnet.
        /// * `CannotUseSystemAccount`: The destination coldkey is the protocol-owned basket escrow.
        ///
        /// # Events
        /// May emit a `StakeAndHotkeyTransferred` event on success.
        #[pallet::call_index(143)]
        #[pallet::weight((
            <T as crate::pallet::Config>::WeightInfo::transfer_stake_and_hotkey()
                .saturating_add(Pallet::<T>::lending_lock_change_weight())
                .saturating_add(Pallet::<T>::lending_lock_change_weight())
                .saturating_add(Pallet::<T>::staking_hotkeys_walk_bound()),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn transfer_stake_and_hotkey(
            origin: OriginFor<T>,
            destination_coldkey: T::AccountId,
            origin_hotkey: T::AccountId,
            destination_hotkey: T::AccountId,
            origin_netuid: NetUid,
            destination_netuid: NetUid,
            alpha_amount: AlphaBalance,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            Self::with_actual_weight(
                Self::do_transfer_stake_and_hotkey(
                    origin,
                    destination_coldkey,
                    origin_hotkey,
                    destination_hotkey,
                    origin_netuid,
                    destination_netuid,
                    alpha_amount,
                ),
                <T as crate::pallet::Config>::WeightInfo::transfer_stake_and_hotkey()
                    .saturating_add(Self::lending_lock_actual_weight(&coldkey, origin_netuid))
                    .saturating_add(Self::lending_lock_actual_weight(
                        &coldkey,
                        destination_netuid,
                    ))
                    .saturating_add(Self::staking_hotkeys_walk_actual(&coldkey)),
            )
        }

        /// Locks additional miner collateral (in alpha) on the signer's own
        /// hotkey.
        ///
        /// Prefers free alpha already staked on that `(hotkey, coldkey)`
        /// position and only buys the shortfall with TAO. Used to top up
        /// registration collateral voluntarily — for example to meet a
        /// validator-published per-machine requirement on resource subnets.
        /// The lock is released back through earned emission exactly like
        /// registration collateral (it is the same lock), keeps the existing
        /// drain-ratio snapshot, and is credited against the collateral
        /// requirement on re-registration.
        ///
        /// # Arguments
        /// * `origin`: Signed by the coldkey that owns `hotkey`.
        /// * `netuid`: The subnet to lock collateral on.
        /// * `hotkey`: The miner hotkey the collateral attaches to.
        /// * `alpha`: Alpha of collateral to add. Fully covered by free
        ///   stake when possible; otherwise the unpaid remainder is bought
        ///   with TAO (that remainder must meet the staking minimum).
        /// * `limit_price`: Worst alpha price (RAO per alpha) accepted for any
        ///   TAO→alpha buy of the shortfall. Fill-or-kill: the buy fails with
        ///   `SlippageTooHigh` instead of executing above this price. Pass the
        ///   current spot (or spot × (1 + tolerance)) — never the swap max.
        ///
        /// # Errors
        /// * `RegistrationNotPermittedOnRootSubnet`: `netuid` is the root network.
        /// * `SubnetNotExists`: The subnet does not exist.
        /// * `HotKeyAccountNotExists`: The hotkey account does not exist.
        /// * `NonAssociatedColdKey`: The signer does not own `hotkey`.
        /// * `AmountTooLow`: `alpha` is zero, or the buy remainder is below
        ///   the minimum stake.
        /// * `NotEnoughBalanceToStake`: The coldkey cannot cover the buy remainder.
        /// * `SlippageTooHigh`: The shortfall buy would clear above `limit_price`.
        ///
        /// # Events
        /// Emits `CollateralLocked` on success.
        #[pallet::call_index(144)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::add_collateral()
            .saturating_add(Pallet::<T>::staking_hotkeys_walk_bound()))]
        pub fn add_collateral(
            origin: OriginFor<T>,
            netuid: NetUid,
            hotkey: T::AccountId,
            alpha: AlphaBalance,
            limit_price: TaoBalance,
        ) -> DispatchResultWithPostInfo {
            let coldkey = ensure_signed(origin.clone())?;
            Self::with_actual_weight(
                Self::do_add_collateral(origin, netuid, hotkey, alpha, limit_price),
                <T as crate::pallet::Config>::WeightInfo::add_collateral()
                    .saturating_add(Self::staking_hotkeys_walk_actual(&coldkey)),
            )
        }

        /// Sets the self-maintaining collateral floor for the signer's hotkey
        /// on a subnet.
        ///
        /// The drain never releases the lock below the floor, and while the
        /// lock is under it, earned emission is captured into the lock until
        /// the floor is met — so a miner tracking a validator-published
        /// collateral requirement does not need to keep re-locking drained
        /// funds. Zero clears the floor and restores pure drain behavior.
        ///
        /// # Arguments
        /// * `origin`: Signed by the coldkey that owns `hotkey`.
        /// * `netuid`: The subnet the floor applies to.
        /// * `hotkey`: The miner hotkey the floor applies to.
        /// * `min_locked`: The floor, in alpha; zero clears it.
        ///
        /// # Errors
        /// * `RegistrationNotPermittedOnRootSubnet`: `netuid` is the root network.
        /// * `SubnetNotExists`: The subnet does not exist.
        /// * `HotKeyAccountNotExists`: The hotkey account does not exist.
        /// * `NonAssociatedColdKey`: The signer does not own `hotkey`.
        ///
        /// # Events
        /// Emits `MinCollateralSet` on success.
        #[pallet::call_index(145)]
        #[pallet::weight(<T as crate::pallet::Config>::WeightInfo::set_min_collateral())]
        pub fn set_min_collateral(
            origin: OriginFor<T>,
            netuid: NetUid,
            hotkey: T::AccountId,
            min_locked: AlphaBalance,
        ) -> DispatchResult {
            Self::do_set_min_collateral(origin, netuid, hotkey, min_locked)
        }

        /// Feeds the TAO/USD price in gamma units (10^9 per US dollar) per TAO, at most once per
        /// block. Signed by the oracle, which pays no fee when the feed succeeds.
        #[pallet::call_index(157)]
        #[pallet::weight((<T as Config>::WeightInfo::feed_tao_usd_price(), DispatchClass::Normal, Pays::Yes))]
        pub fn feed_tao_usd_price(origin: OriginFor<T>, price: u64) -> DispatchResultWithPostInfo {
            Self::do_feed_tao_usd_price(origin, price)?;
            Ok(Pays::No.into())
        }

        /// Buys alpha on `netuid` with `amount` TAO, burns it, and credits its gamma to the
        /// signer's deposit at `hotkey`, which must have `daily_spend_cap` when it is given, or
        /// opens with it, `None` being no cap. Fails below `min_amount_out` gamma.
        #[pallet::call_index(166)]
        #[pallet::weight((<T as Config>::WeightInfo::mint_gamma(), DispatchClass::Normal, Pays::Yes))]
        pub fn mint_gamma(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            amount: TaoBalance,
            min_amount_out: GammaBalance,
            daily_spend_cap: Option<GammaBalance>,
        ) -> DispatchResult {
            Self::do_mint_gamma(
                origin,
                hotkey,
                netuid,
                amount,
                min_amount_out,
                daily_spend_cap,
            )
        }

        /// Burns up to `alpha_amount` of the signer's stake on `origin_hotkey`, as
        /// `burn_alpha` does, and credits its gamma to the signer's deposit at
        /// `destination_hotkey`, which must have `daily_spend_cap` when it is given, or opens
        /// with it, `None` being no cap. Fails below `min_amount_out` gamma.
        #[pallet::call_index(167)]
        #[pallet::weight((<T as Config>::WeightInfo::mint_gamma_with_stake(), DispatchClass::Normal, Pays::Yes))]
        pub fn mint_gamma_with_stake(
            origin: OriginFor<T>,
            origin_hotkey: T::AccountId,
            destination_hotkey: T::AccountId,
            netuid: NetUid,
            alpha_amount: AlphaBalance,
            min_amount_out: GammaBalance,
            daily_spend_cap: Option<GammaBalance>,
        ) -> DispatchResult {
            Self::do_mint_gamma_with_stake(
                origin,
                origin_hotkey,
                destination_hotkey,
                netuid,
                alpha_amount,
                min_amount_out,
                daily_spend_cap,
            )
        }

        /// Moves up to `amount` gamma from the signer's deposit at `origin_hotkey` to
        /// `destination_hotkey`: the whole balance, or at least 0.1 gamma leaving at least as
        /// much. A move that empties the origin closes it. A destination that has a deposit must
        /// have a daily spend cap no looser than the origin's.
        #[pallet::call_index(160)]
        #[pallet::weight((<T as Config>::WeightInfo::move_gamma(), DispatchClass::Normal, Pays::Yes))]
        pub fn move_gamma(
            origin: OriginFor<T>,
            origin_hotkey: T::AccountId,
            destination_hotkey: T::AccountId,
            netuid: NetUid,
            amount: GammaBalance,
        ) -> DispatchResult {
            Self::do_move_gamma(origin, origin_hotkey, destination_hotkey, netuid, amount)
        }

        /// Closes the signer's empty gamma deposit at `hotkey`, releasing the hotkey.
        #[pallet::call_index(161)]
        #[pallet::weight((<T as Config>::WeightInfo::close_gamma_deposit(), DispatchClass::Normal, Pays::Yes))]
        pub fn close_gamma_deposit(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
        ) -> DispatchResultWithPostInfo {
            Self::do_close_gamma_deposit(origin, hotkey, netuid)?;
            Ok(Pays::No.into())
        }

        // Call indices 158 (`mint_gamma`), 159 (`mint_gamma_with_stake`), 164 (`spend_gamma`) and
        // 165 (`set_service`) took a deposit's spender, and 162 (`set_gamma_deposit_spender`) set
        // it; they are retired: a deposit's hotkey spends it. Do not reuse these indices.

        /// Sets the daily spend cap of the signer's gamma deposit at `hotkey`; `None` removes it.
        /// A changed cap keeps what the deposit can spend now, up to the new cap.
        #[pallet::call_index(163)]
        #[pallet::weight((<T as Config>::WeightInfo::set_gamma_deposit_daily_spend_cap(), DispatchClass::Normal, Pays::Yes))]
        pub fn set_gamma_deposit_daily_spend_cap(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            daily_spend_cap: Option<GammaBalance>,
        ) -> DispatchResult {
            Self::do_set_gamma_deposit_daily_spend_cap(origin, hotkey, netuid, daily_spend_cap)
        }

        /// Spends `amount` of the signer's gamma deposit on `netuid` at `service`, a hotkey with
        /// a service on the subnet, and adds it to what the signer has spent there. The amount is
        /// at least 0.1 gamma unless it empties the deposit, and within the deposit's balance
        /// and what its daily spend cap allows. Pays no fee: an invalid spend is refused before
        /// it enters a block, and a valid one burns its amount.
        #[pallet::call_index(168)]
        #[pallet::weight((<T as Config>::WeightInfo::spend_gamma(), DispatchClass::Normal, Pays::No))]
        pub fn spend_gamma(
            origin: OriginFor<T>,
            service: T::AccountId,
            netuid: NetUid,
            amount: GammaBalance,
        ) -> DispatchResult {
            Self::do_spend_gamma(origin, service, netuid, amount)
        }

        /// Moves up to `amount` gamma from the signer's balance on `netuid` to its deposit at
        /// `hotkey`, which must have `daily_spend_cap` when it is given, or opens with it, `None`
        /// being no cap. The amount is the whole balance, or at least 0.1 gamma leaving at least
        /// as much.
        #[pallet::call_index(175)]
        #[pallet::weight((<T as Config>::WeightInfo::deposit_gamma(), DispatchClass::Normal, Pays::Yes))]
        pub fn deposit_gamma(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            amount: GammaBalance,
            daily_spend_cap: Option<GammaBalance>,
        ) -> DispatchResult {
            Self::do_deposit_gamma(origin, hotkey, netuid, amount, daily_spend_cap)
        }

        /// Moves up to `amount` gamma from the signer's deposit at `hotkey` to its balance on
        /// `netuid`: the whole deposit, or at least 0.1 gamma leaving at least as much. A
        /// withdrawal that empties the deposit closes it.
        #[pallet::call_index(176)]
        #[pallet::weight((<T as Config>::WeightInfo::withdraw_gamma(), DispatchClass::Normal, Pays::Yes))]
        pub fn withdraw_gamma(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            netuid: NetUid,
            amount: GammaBalance,
        ) -> DispatchResult {
            Self::do_withdraw_gamma(origin, hotkey, netuid, amount)
        }

        /// Sends exactly `amount` gamma on `netuid` from the signer's balance, or its deposit at
        /// `origin_hotkey`, to another coldkey's balance, or its deposit at `destination_hotkey`:
        /// at least 0.1 gamma, leaving none or at least as much. A deposit that does not exist
        /// opens with no daily spend cap, only at a hotkey no other coldkey owns and while
        /// `destination_coldkey` holds fewer than 32 across subnets, its own included, and has no
        /// coldkey swap underway. A transfer that empties a source deposit closes it.
        #[pallet::call_index(177)]
        #[pallet::weight((Pallet::<T>::transfer_gamma_weight(destination_hotkey.is_some()), DispatchClass::Normal, Pays::Yes))]
        pub fn transfer_gamma(
            origin: OriginFor<T>,
            destination_coldkey: T::AccountId,
            origin_hotkey: Option<T::AccountId>,
            destination_hotkey: Option<T::AccountId>,
            netuid: NetUid,
            amount: GammaBalance,
        ) -> DispatchResult {
            Self::do_transfer_gamma(
                origin,
                destination_coldkey,
                origin_hotkey,
                destination_hotkey,
                netuid,
                amount,
            )
        }

        /// Sets the service of the coldkey's hotkey on the subnet: the url where it describes its
        /// services. The hotkey must be registered on the subnet with a validator permit, or be
        /// the subnet owner's hotkey signed for by the subnet owner. An empty url removes the
        /// service.
        #[pallet::call_index(169)]
        #[pallet::weight((<T as Config>::WeightInfo::set_service(), DispatchClass::Normal, Pays::Yes))]
        pub fn set_service(
            origin: OriginFor<T>,
            netuid: NetUid,
            hotkey: T::AccountId,
            url: BoundedVec<u8, ConstU32<MAX_SERVICE_URL_LEN>>,
        ) -> DispatchResult {
            Self::do_set_service(origin, netuid, hotkey, url)
        }

        /// Authorizes an account to set weights for this registered hotkey on one mechanism.
        #[pallet::call_index(170)]
        #[pallet::weight(T::DbWeight::get().reads_writes(5, 2).saturating_add(Pallet::<T>::hotkey_owner_policy_weight()))]
        pub fn set_mech_weight_delegate(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            delegate: Option<T::AccountId>,
        ) -> DispatchResult {
            Self::do_set_mech_weight_delegate(origin, netuid, mecid, delegate)
        }

        /// Sets weights as the validator's authorized delegate on this mechanism only.
        #[pallet::call_index(171)]
        #[pallet::weight((Pallet::<T>::set_mechanism_weights_weight(*netuid, dests.len() as u32).saturating_add(T::DbWeight::get().reads(4)).saturating_add(Pallet::<T>::hotkey_owner_policy_weight()), DispatchClass::Normal, Pays::Yes))]
        pub fn set_mechanism_weights_for(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            hotkey: T::AccountId,
            dests: Vec<u16>,
            weights: Vec<u16>,
            version_key: u64,
        ) -> DispatchResult {
            if Self::get_commit_reveal_weights_enabled(netuid) {
                Err(Error::<T>::CommitRevealEnabled.into())
            } else {
                Self::do_set_mechanism_weights_for(
                    origin,
                    netuid,
                    mecid,
                    hotkey,
                    dests,
                    weights,
                    version_key,
                )
            }
        }

        /// Commits a weight hash for the validator through its mechanism delegate.
        #[pallet::call_index(172)]
        #[pallet::weight((<T as Config>::WeightInfo::commit_mechanism_weights().saturating_add(T::DbWeight::get().reads(4)).saturating_add(Pallet::<T>::hotkey_owner_policy_weight()), DispatchClass::Normal, Pays::Yes))]
        pub fn commit_mechanism_weights_for(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            hotkey: T::AccountId,
            commit_hash: H256,
        ) -> DispatchResult {
            Self::do_commit_mechanism_weights_for(origin, netuid, mecid, hotkey, commit_hash)
        }

        /// Reveals a validator's hash commit through its mechanism delegate.
        #[pallet::call_index(173)]
        #[pallet::weight((Pallet::<T>::reveal_mechanism_weights_weight(*netuid, uids.len() as u32).saturating_add(T::DbWeight::get().reads(4)).saturating_add(Pallet::<T>::hotkey_owner_policy_weight()), DispatchClass::Normal, Pays::Yes))]
        pub fn reveal_mechanism_weights_for(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            hotkey: T::AccountId,
            uids: Vec<u16>,
            values: Vec<u16>,
            salt: Vec<u16>,
            version_key: u64,
        ) -> DispatchResult {
            Self::do_reveal_mechanism_weights_for(
                origin,
                netuid,
                mecid,
                hotkey,
                uids,
                values,
                salt,
                version_key,
            )
        }

        /// Commits timelocked weights for a validator through its mechanism delegate.
        #[pallet::call_index(174)]
        #[pallet::weight((Pallet::<T>::timelock_weight_for_mode(*netuid, <T as Config>::WeightInfo::commit_timelocked_mechanism_weights(), <T as Config>::WeightInfo::commit_timelocked_mechanism_weights_null()).saturating_add(T::DbWeight::get().reads(4)).saturating_add(Pallet::<T>::hotkey_owner_policy_weight()), DispatchClass::Normal, Pays::Yes))]
        pub fn commit_timelocked_mechanism_weights_for(
            origin: OriginFor<T>,
            netuid: NetUid,
            mecid: MechId,
            hotkey: T::AccountId,
            commit: BoundedVec<u8, ConstU32<MAX_CRV3_COMMIT_SIZE_BYTES>>,
            reveal_round: u64,
            commit_reveal_version: u16,
        ) -> DispatchResult {
            Self::do_commit_timelocked_mechanism_weights_for(
                origin,
                netuid,
                mecid,
                hotkey,
                commit,
                reveal_round,
                commit_reveal_version,
            )
        }

        /// Releases a hotkey the signer owns so any coldkey can associate it. The reverse of
        /// `try_associate_hotkey`, refused while anything still refers to the hotkey: stake, a
        /// registration, children, take, a root fund or claim, an auto-stake route, swap lineage,
        /// voting power, a lease payout, a gamma deposit, a service, collateral or a lock.
        #[pallet::call_index(178)]
        #[pallet::weight((Pallet::<T>::disassociate_hotkey_weight(), DispatchClass::Normal, Pays::Yes))]
        pub fn disassociate_hotkey(origin: OriginFor<T>, hotkey: T::AccountId) -> DispatchResult {
            let coldkey = ensure_signed(origin)?;
            Self::do_disassociate_hotkey(&coldkey, &hotkey)
        }

        /// Emit a bounded (at most 256 bytes), per-subnet rate-limited remark scoped to `netuid`.
        ///
        /// Signed origin must be the current owner coldkey of `netuid` (including via
        /// `ProxyType::Owner`). Enforces a 100-block cooldown per subnet.
        #[pallet::call_index(181)]
        #[pallet::weight((
            T::DbWeight::get()
                .reads_writes(3, 1)
                .saturating_add(Weight::from_parts(20_000_000, 0)),
            DispatchClass::Normal,
            Pays::Yes
        ))]
        pub fn subnet_owner_remark(
            origin: OriginFor<T>,
            netuid: NetUid,
            remark: Vec<u8>,
        ) -> DispatchResult {
            let who = ensure_signed(origin)?;
            Self::do_subnet_owner_remark(&who, netuid, remark)
        }

        /// Redeems `shares` (or all owed shares when `None`) of a validator's beta basket directly
        /// to the caller's free TAO balance, leaving root stake, the root withdrawal hold, and
        /// separately owed deferred dividends untouched.
        #[pallet::call_index(182)]
        #[pallet::weight(Pallet::<T>::redeem_basket_declared_weight_for(&hotkey, *shares))]
        pub fn redeem_basket(
            origin: OriginFor<T>,
            hotkey: T::AccountId,
            shares: Option<u64>,
            min_tao_out: TaoBalance,
        ) -> DispatchResultWithPostInfo {
            let coldkey: T::AccountId = ensure_signed(origin)?;
            Self::do_redeem_basket(coldkey, hotkey, shares, min_tao_out)
        }

        /// Grants or revokes one-shot permission for `source_coldkey` to merge into the
        /// caller via `swap_coldkey`. Required only when the destination already exists on
        /// chain; fresh unused destinations still accept `swap_coldkey` in a single call.
        #[pallet::call_index(201)]
        #[pallet::weight((<T as Config>::WeightInfo::allow_coldkey_swap_from(), DispatchClass::Normal, Pays::Yes))]
        pub fn allow_coldkey_swap_from(
            origin: OriginFor<T>,
            source_coldkey: Option<T::AccountId>,
        ) -> DispatchResult {
            let destination_coldkey = ensure_signed(origin)?;
            Self::do_allow_coldkey_swap_from(&destination_coldkey, source_coldkey)
        }
    }
}
