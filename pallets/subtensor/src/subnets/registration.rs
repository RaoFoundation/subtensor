use super::*;
use alloc::vec::Vec;
use frame_support::dispatch::DispatchResultWithPostInfo;
use frame_support::storage::{TransactionOutcome, with_transaction};
use frame_support::weights::Weight;
use sp_core::{H256, U256};
use sp_io::hashing::{keccak_256, sha2_256};
use sp_runtime::Saturating;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, MechId, NetUid, Token};
use system::pallet_prelude::BlockNumberFor;

const LOG_TARGET: &str = "runtime::subtensor::registration";

impl<T: Config> pallet_commitments::CommitBurnInterface<T::AccountId> for Pallet<T> {
    type Error = DispatchError;

    fn ensure_mechanism(netuid: NetUid, mecid: MechId) -> Result<(), Self::Error> {
        Self::ensure_mechanism_exists(netuid, mecid)
    }

    fn ensure_coldkey_hotkey(
        netuid: NetUid,
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
    ) -> Result<(), Self::Error> {
        ensure!(
            Self::is_hotkey_registered_on_network(netuid, hotkey),
            Error::<T>::HotKeyNotRegisteredInSubNet
        );
        ensure!(
            Self::coldkey_owns_hotkey(coldkey, hotkey),
            Error::<T>::NonAssociatedColdKey
        );
        Ok(())
    }

    fn burn_enabled(netuid: NetUid, mecid: MechId, channel: u8) -> bool {
        Self::get_commit_burn(netuid, mecid, channel).is_some()
    }

    fn current_price(
        netuid: NetUid,
        mecid: MechId,
        channel: u8,
    ) -> Option<pallet_commitments::CommitBurnParameters> {
        Self::get_commit_burn(netuid, mecid, channel)
    }

    fn pay(
        netuid: NetUid,
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        amount: TaoBalance,
    ) -> Result<AlphaBalance, Self::Error> {
        // Registration clips to keep-alive; reject that short fill before swapping.
        ensure!(
            Self::get_keep_alive_balance(coldkey) >= amount,
            Error::<T>::NotEnoughBalanceToStake
        );
        Self::pay_registration_with_result(netuid, hotkey, coldkey, amount, TaoBalance::ZERO, false)
            .map(|payment| payment.alpha_recycled)
    }

    fn bump(netuid: NetUid, mecid: MechId, channel: u8) {
        let index = Self::get_mechanism_storage_index(netuid, mecid);
        if let Some(mut config) = Self::get_commit_burn(netuid, mecid, channel) {
            config.burn = TaoBalance::from(Self::bumped_registration_price(
                config.burn.into(),
                config.min_burn.into(),
                config.max_burn.into(),
                config.increase_mult.max(U64F64::saturating_from_num(1)),
            ));
            config.last_update_block = Self::get_current_block_as_u64();
            pallet_commitments::CommitBurnConfig::<T>::insert((index, channel), config);
        }
    }

    fn payment_weight() -> Weight {
        // Reuse the registration envelope for the shared transfer/swap/recycle
        // path. Reference benchmarking for the composed extrinsic remains pending.
        <<T as Config>::WeightInfo as crate::weights::WeightInfo>::burned_register()
    }
}

/// Allow periodic challenge refresh plus signing and propagation time.
pub(crate) const POW_MAX_WORK_AGE_BLOCKS: u64 = 5;

/// Why a registration was refused before its payment ran, and therefore what it pays:
/// the fixed pre-check reads, or — after the prune search on a full subnet, which walks
/// the owner's hotkeys and every uid — the declared registration weight.
enum RegistrationRefusal {
    BeforePruneSearch(DispatchError),
    AfterPruneSearch(DispatchError),
}

impl<T: Config> Pallet<T> {
    /// Registration challenge binds the subnet, recent block, hotkey and signing
    /// coldkey. Changing any of them invalidates mined work.
    pub fn create_registration_seal(
        netuid: NetUid,
        work_block: u64,
        nonce: u64,
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
    ) -> H256 {
        let mut payload = b"subtensor-pow-register-v1".to_vec();
        payload.extend_from_slice(&u16::from(netuid).to_le_bytes());
        payload.extend_from_slice(Self::get_block_hash_from_u64(work_block).as_bytes());
        payload.extend_from_slice(&hotkey.encode());
        payload.extend_from_slice(&coldkey.encode());
        payload.extend_from_slice(&nonce.to_le_bytes());
        H256::from(keccak_256(&sha2_256(&payload)))
    }

    /// Fixed-cost, read-only admission check used both by the transaction pool
    /// and dispatch. Capacity replacement is deliberately checked only during
    /// dispatch, so pool admission cannot force a full subnet pruning scan.
    pub fn check_pow_registration(
        coldkey: &T::AccountId,
        netuid: NetUid,
        work_block: u64,
        nonce: u64,
        work: &[u8; 32],
        hotkey: &T::AccountId,
    ) -> Result<(), Error<T>> {
        ensure!(
            !netuid.is_root(),
            Error::<T>::RegistrationNotPermittedOnRootSubnet
        );
        ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);
        ensure!(
            Self::get_network_pow_registration_allowed(netuid),
            Error::<T>::SubNetRegistrationDisabled
        );
        ensure!(
            !Uids::<T>::contains_key(netuid, hotkey),
            Error::<T>::HotKeyAlreadyRegisteredInSubNet
        );
        ensure!(
            Self::get_max_allowed_uids(netuid) != 0,
            Error::<T>::NoNeuronIdAvailable
        );
        ensure!(
            RegistrationsThisBlock::<T>::get(netuid) < MaxRegistrationsPerBlock::<T>::get(netuid),
            Error::<T>::TooManyRegistrationsThisBlock
        );
        let now = Self::get_current_block_as_u64();
        ensure!(
            work_block < now && now.saturating_sub(work_block) <= POW_MAX_WORK_AGE_BLOCKS,
            Error::<T>::InvalidWorkBlock
        );
        ensure!(
            LastPowRegistrationBlock::<T>::get(hotkey).is_none_or(|last| work_block > last),
            Error::<T>::InvalidWorkBlock
        );
        ensure!(
            Self::get_block_hash_from_u64(work_block) != H256::zero(),
            Error::<T>::InvalidWorkBlock
        );
        let hash = H256::from(*work);
        ensure!(
            hash == Self::create_registration_seal(netuid, work_block, nonce, hotkey, coldkey),
            Error::<T>::InvalidSeal
        );
        ensure!(
            Self::hash_meets_difficulty(&hash, U256::from(Self::effective_pow_difficulty(netuid))),
            Error::<T>::InvalidDifficulty
        );
        ensure!(
            Self::is_subnet_account_id(hotkey).is_none(),
            Error::<T>::CannotUseSystemAccount
        );
        ensure!(
            Owner::<T>::try_get(hotkey).map_or(true, |owner| owner == *coldkey),
            Error::<T>::NonAssociatedColdKey
        );
        // A fee-free call must not decode unbounded legacy ownership indexes.
        // New identities stay within the existing coldkey staking-work budget;
        // an already-associated hotkey does not grow either list.
        if !Owner::<T>::contains_key(hotkey) {
            ensure!(
                OwnedHotkeys::<T>::decode_len(coldkey).unwrap_or(0)
                    < crate::MAX_STAKING_HOTKEYS as usize
                    && StakingHotkeys::<T>::decode_len(coldkey).unwrap_or(0)
                        < crate::MAX_STAKING_HOTKEYS as usize,
                Error::<T>::TooManyStakingHotkeys
            );
        }
        Ok(())
    }

    /// The proof pays for admission, not a TAO transfer. Registration and proof
    /// consumption are atomic, including ownership and full-subnet replacement.
    pub fn do_pow_register(
        origin: OriginFor<T>,
        netuid: NetUid,
        work_block: u64,
        nonce: u64,
        work: [u8; 32],
        hotkey: T::AccountId,
    ) -> DispatchResult {
        let coldkey = ensure_signed(origin)?;
        Self::check_pow_registration(&coldkey, netuid, work_block, nonce, &work, &hotkey)?;
        with_transaction(|| {
            let result = (|| -> DispatchResult {
                Self::create_account_if_non_existent(&coldkey, &hotkey)?;
                let uid = Self::register_neuron(netuid, &hotkey)?;
                // Legacy replacement protects the owner's primary hotkey by
                // returning early. Never consume work for a skipped replacement.
                ensure!(
                    Uids::<T>::get(netuid, &hotkey) == Some(uid),
                    Error::<T>::NoNeuronIdAvailable
                );
                Self::bump_pow_difficulty_after_registration(netuid);
                LastPowRegistrationBlock::<T>::insert(&hotkey, work_block);
                RegistrationsThisBlock::<T>::mutate(netuid, |count| count.saturating_inc());
                Self::deposit_event(Event::NeuronRegistered(netuid, uid, hotkey.clone()));
                Ok(())
            })();
            match result {
                Ok(()) => TransactionOutcome::Commit(Ok(())),
                Err(error) => TransactionOutcome::Rollback(Err(error)),
            }
        })
    }

    pub fn register_neuron(netuid: NetUid, hotkey: &T::AccountId) -> Result<u16, DispatchError> {
        Self::register_neuron_with_prune(netuid, hotkey, None)
    }

    fn register_neuron_with_prune(
        netuid: NetUid,
        hotkey: &T::AccountId,
        precomputed_prune: Option<u16>,
    ) -> Result<u16, DispatchError> {
        let block_number: u64 = Self::get_current_block_as_u64();
        let current_subnetwork_n: u16 = Self::get_subnetwork_n(netuid);

        if current_subnetwork_n < Self::get_max_allowed_uids(netuid) {
            // No replacement required, the uid appends the subnetwork.
            let neuron_uid = current_subnetwork_n;

            // Expand subnetwork with new account.
            Self::append_neuron(netuid, hotkey, block_number);
            log::debug!("add new neuron account");

            Ok(neuron_uid)
        } else {
            match precomputed_prune.or_else(|| Self::get_neuron_to_prune(netuid)) {
                Some(uid_to_replace) => {
                    ensure!(
                        Self::replace_neuron(netuid, uid_to_replace, hotkey, block_number),
                        Error::<T>::NoNeuronIdAvailable
                    );
                    log::debug!("prune neuron");
                    Ok(uid_to_replace)
                }
                None => Err(Error::<T>::NoNeuronIdAvailable.into()),
            }
        }
    }

    pub fn do_register(
        origin: OriginFor<T>,
        netuid: NetUid,
        hotkey: T::AccountId,
    ) -> DispatchResult {
        Self::do_register_with_post_info(origin, netuid, hotkey)
            .map(|_| ())
            .map_err(|error| error.error)
    }

    /// Reads and account writes the registration pre-checks perform at most: the subnet,
    /// its registration flag, the uid map, the burn and collateral parameters, the
    /// caller's balance, the hotkey account (created if missing), the coldkey's
    /// `StakingHotkeys`, and the subnet's capacity and prune candidate.
    pub fn registration_precheck_weight() -> Weight {
        T::DbWeight::get()
            .reads_writes(20, 4)
            .saturating_add(Self::hotkey_owner_policy_weight())
    }

    /// [`Self::do_register`] that charges a registration refused by its pre-checks
    /// [`Self::registration_precheck_weight`] instead of the benchmarked registration.
    /// A registration that fails inside its payment-and-register transaction keeps the
    /// declared weight: it ran the swap before rolling back.
    pub fn do_register_with_post_info(
        origin: OriginFor<T>,
        netuid: NetUid,
        hotkey: T::AccountId,
    ) -> DispatchResultWithPostInfo {
        // 1) coldkey pays
        let coldkey = ensure_signed(origin)?;
        log::debug!("do_register( coldkey:{coldkey:?} netuid:{netuid:?} hotkey:{hotkey:?} )");

        // A contract or precompile can dispatch a call that creation cannot inspect.
        ensure!(
            !subtensor_runtime_common::crowdloan_context::is_finalizing(),
            Self::fail_with_weight(
                pallet_crowdloan::Error::<T>::FinalizationCallNotAllowed,
                Self::registration_precheck_weight(),
            )
        );

        let (burned_share, collateral_topup, prune_uid) = Self::check_registration(
            &coldkey, netuid, &hotkey,
        )
        .map_err(|refusal| match refusal {
            RegistrationRefusal::BeforePruneSearch(error) => {
                Self::fail_with_weight(error, Self::registration_precheck_weight())
            }
            // The prune search walks the owner's hotkeys and every uid; it is the
            // benchmarked registration's own scan, so its refusal keeps the declaration.
            RegistrationRefusal::AfterPruneSearch(error) => error.into(),
        })?;

        Self::execute_registration(
            &coldkey,
            netuid,
            &hotkey,
            burned_share,
            collateral_topup,
            prune_uid,
        )?;
        Ok(().into())
    }

    /// Steps 2-7 of a registration: every check before the payment, none of which can
    /// fail after a swap ran. Returns the burned share, collateral top-up, and any
    /// precomputed prune candidate when the subnet is already at capacity.
    fn check_registration(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
    ) -> Result<(TaoBalance, TaoBalance, Option<u16>), RegistrationRefusal> {
        let (burned_share, collateral_topup) =
            Self::check_registration_inner(coldkey, netuid, hotkey)
                .map_err(RegistrationRefusal::BeforePruneSearch)?;
        // 7) capacity check + prune candidate if full
        let max_n = Self::get_max_allowed_uids(netuid);
        ensure!(
            max_n != 0,
            RegistrationRefusal::BeforePruneSearch(Error::<T>::NoNeuronIdAvailable.into())
        );
        let current_n = Self::get_subnetwork_n(netuid);
        let prune_uid = if current_n >= max_n {
            Some(Self::get_neuron_to_prune(netuid).ok_or_else(|| {
                RegistrationRefusal::AfterPruneSearch(Error::<T>::NoNeuronIdAvailable.into())
            })?)
        } else {
            None
        };
        Ok((burned_share, collateral_topup, prune_uid))
    }

    /// Steps 2-6 of a registration: the fixed-cost reads and the account pairing.
    fn check_registration_inner(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
    ) -> Result<(TaoBalance, TaoBalance), DispatchError> {
        // 2) network validity
        ensure!(
            !netuid.is_root(),
            Error::<T>::RegistrationNotPermittedOnRootSubnet
        );
        ensure!(Self::if_subnet_exist(netuid), Error::<T>::SubnetNotExists);

        // 3) registrations allowed
        ensure!(
            Self::get_network_registration_allowed(netuid),
            Error::<T>::SubNetRegistrationDisabled
        );

        // 4) hotkey not already registered
        ensure!(
            !Uids::<T>::contains_key(netuid, hotkey),
            Error::<T>::HotKeyAlreadyRegisteredInSubNet
        );

        // 5) compute current burn price.
        // This has already been decayed in `on_initialize` for this block, and
        // successful registrations in the same block bump it immediately.
        //
        // The price is split by the subnet's collateral lock share (p): the
        // `(1 - p)` share is burned, and the `p` share is locked to the hotkey
        // as miner collateral. Standing collateral from a previous
        // registration of this hotkey is credited against the requirement, so
        // a returning miner only tops up the shortfall.
        let registration_cost: TaoBalance = Self::get_burn(netuid);
        let collateral_requirement: TaoBalance =
            Self::get_collateral_requirement_tao(netuid, registration_cost);
        let burned_share: TaoBalance = registration_cost.saturating_sub(collateral_requirement);
        let collateral_topup: TaoBalance =
            Self::get_collateral_topup_tao(netuid, hotkey, coldkey, registration_cost);
        let total_charge: TaoBalance = burned_share.saturating_add(collateral_topup);

        // `transfer_tao_to_subnet` uses Preservation::Preserve and silently
        // clips to keep-alive balance. Reject that partial fill up front
        // (same guard as `do_add_collateral`).
        ensure!(
            Self::get_keep_alive_balance(coldkey) >= total_charge.into(),
            Error::<T>::NotEnoughBalanceToStake
        );

        // 6) ensure pairing exists and is correct
        Self::create_account_if_non_existent(coldkey, hotkey)?;
        ensure!(
            Self::coldkey_owns_hotkey(coldkey, hotkey),
            Error::<T>::NonAssociatedColdKey
        );
        // A collateral top-up stakes to the hotkey and so appends it to the coldkey's
        // `StakingHotkeys`; refuse before charging when that list is at its cap.
        if !collateral_topup.is_zero() {
            Self::ensure_staking_hotkeys_can_grow(coldkey, hotkey)?;
        }

        Ok((burned_share, collateral_topup))
    }

    /// Steps 8-12 of a registration: one atomic payment (burn + collateral) then the
    /// register. A failure after the swap must not leave a partial charge.
    fn execute_registration(
        coldkey: &T::AccountId,
        netuid: NetUid,
        hotkey: &T::AccountId,
        burned_share: TaoBalance,
        collateral_topup: TaoBalance,
        prune_uid: Option<u16>,
    ) -> DispatchResult {
        with_transaction(|| {
            let result = (|| -> Result<u16, DispatchError> {
                Self::pay_registration(netuid, hotkey, coldkey, burned_share, collateral_topup)?;

                let neuron_uid = Self::register_neuron_with_prune(netuid, hotkey, prune_uid)?;

                Self::bump_registration_price_after_registration(netuid);
                RegistrationsThisBlock::<T>::mutate(netuid, |val| val.saturating_inc());
                Self::increase_rao_recycled(netuid, burned_share.into());

                log::debug!(
                    "NeuronRegistered( netuid:{netuid:?} uid:{neuron_uid:?} hotkey:{hotkey:?} )"
                );
                Self::deposit_event(Event::NeuronRegistered(netuid, neuron_uid, hotkey.clone()));
                Ok(neuron_uid)
            })();

            match result {
                Ok(_) => TransactionOutcome::Commit(Ok(())),
                Err(e) => TransactionOutcome::Rollback(Err(e)),
            }
        })
    }

    pub fn do_register_limit(
        origin: OriginFor<T>,
        netuid: NetUid,
        hotkey: T::AccountId,
        limit_price: u64,
    ) -> DispatchResult {
        Self::do_register_limit_with_post_info(origin, netuid, hotkey, limit_price)
            .map(|_| ())
            .map_err(|error| error.error)
    }

    /// [`Self::do_register_limit`] with the refund rule of
    /// [`Self::do_register_with_post_info`]: the price-limit checks are reads only.
    pub fn do_register_limit_with_post_info(
        origin: OriginFor<T>,
        netuid: NetUid,
        hotkey: T::AccountId,
        limit_price: u64,
    ) -> DispatchResultWithPostInfo {
        let coldkey = ensure_signed(origin.clone())?;
        log::debug!(
            "do_register_limit( netuid:{netuid:?} coldkey:{coldkey:?} limit_price:{limit_price:?} )"
        );
        let precheck = Self::registration_precheck_weight();

        // Minimal validation before reading/comparing burn.
        ensure!(
            !netuid.is_root(),
            Self::fail_with_weight(Error::<T>::RegistrationNotPermittedOnRootSubnet, precheck)
        );
        ensure!(
            Self::if_subnet_exist(netuid),
            Self::fail_with_weight(Error::<T>::SubnetNotExists, precheck)
        );

        // Enforce caller limit before entering the shared registration path.
        let registration_cost: TaoBalance = Self::get_burn(netuid);
        let limit_price_tao: TaoBalance = TaoBalance::from(limit_price);

        ensure!(
            registration_cost <= limit_price_tao,
            Self::fail_with_weight(Error::<T>::RegistrationPriceLimitExceeded, precheck)
        );

        // Delegate the full shared registration flow.
        Self::do_register_with_post_info(origin, netuid, hotkey)
    }

    pub fn do_faucet(
        origin: OriginFor<T>,
        block_number: u64,
        nonce: u64,
        work: Vec<u8>,
    ) -> DispatchResult {
        // --- 0. Ensure the faucet is enabled.
        // ensure!(AllowFaucet::<T>::get(), Error::<T>::FaucetDisabled);

        // --- 1. Check that the caller has signed the transaction.
        let coldkey = ensure_signed(origin)?;
        log::debug!("do_faucet( coldkey:{coldkey:?} )");

        // --- 2. Ensure the passed block number is valid, not in the future or too old.
        // Work must have been done within 3 blocks (stops long range attacks).
        let current_block_number: u64 = Self::get_current_block_as_u64();
        ensure!(
            block_number <= current_block_number,
            Error::<T>::InvalidWorkBlock
        );
        ensure!(
            current_block_number.saturating_sub(block_number) < 3,
            Error::<T>::InvalidWorkBlock
        );

        // --- 3. Ensure the supplied work passes the difficulty.
        // H256::from_slice requires exactly 32 bytes. Reject malformed public
        // input before conversion so it cannot panic while importing a block.
        ensure!(work.len() == 32, Error::<T>::InvalidSeal);
        let difficulty: U256 = U256::from(1_000_000); // Base faucet difficulty.
        let work_hash: H256 = Self::vec_to_hash(work.clone());
        ensure!(
            Self::hash_meets_difficulty(&work_hash, difficulty),
            Error::<T>::InvalidDifficulty
        ); // Check that the work meets difficulty.

        // --- 4. Check Work is the product of the nonce, the block number, and hotkey. Add this as used work.
        let seal: H256 = Self::create_seal_hash(block_number, nonce, &coldkey);
        ensure!(seal == work_hash, Error::<T>::InvalidSeal);
        UsedWork::<T>::insert(work.clone(), current_block_number);

        // --- 5. Add Balance via faucet (mint free TAO)
        let balance_to_add: u64 = 1_000_000_000_000;
        let credit = Self::mint_tao(balance_to_add.into());
        let _ = Self::spend_tao(&coldkey, credit, balance_to_add.into());

        // --- 6. Deposit successful event.
        log::debug!("Faucet( coldkey:{coldkey:?} amount:{balance_to_add:?} ) ");
        Self::deposit_event(Event::Faucet(coldkey, balance_to_add));

        // --- 7. Ok and done.
        Ok(())
    }

    pub fn vec_to_hash(vec_hash: Vec<u8>) -> H256 {
        let de_ref_hash = &vec_hash; // b: &Vec<u8>
        let de_de_ref_hash: &[u8] = de_ref_hash; // c: &[u8]
        let real_hash: H256 = H256::from_slice(de_de_ref_hash);
        real_hash
    }

    pub fn get_immune_owner_uids(netuid: NetUid, coldkey: &T::AccountId) -> Vec<u16> {
        let uid_keys: Vec<(u16, T::AccountId)> = (0..Self::get_subnetwork_n(netuid))
            .filter_map(|uid| Some((uid, Keys::<T>::try_get(netuid, uid).ok()?)))
            .collect();
        Self::immune_owner_tuples_from_keys(netuid, coldkey, &uid_keys)
            .into_iter()
            .map(|(uid, _)| uid)
            .collect()
    }

    fn immune_owner_tuples_from_keys(
        netuid: NetUid,
        coldkey: &T::AccountId,
        uid_keys: &[(u16, T::AccountId)],
    ) -> Vec<(u16, T::AccountId)> {
        // Walk this subnet's bounded UID population rather than the owner's
        // lifetime ownership index, which may contain arbitrarily many keys
        // registered elsewhere. Owner is the authoritative association.
        let mut triples: Vec<(u64, u16, T::AccountId)> = uid_keys
            .iter()
            .filter_map(|(uid, hotkey)| {
                if Owner::<T>::try_get(hotkey).ok().as_ref() != Some(coldkey) {
                    return None;
                }
                Some((
                    BlockAtRegistration::<T>::get(netuid, uid),
                    *uid,
                    hotkey.clone(),
                ))
            })
            .collect();

        // Sort by BlockAtRegistration (ascending), then by uid (ascending)
        // Recent registration is priority so that we can let older keys expire (get non-immune)
        triples.sort_by(|(b1, u1, _), (b2, u2, _)| b1.cmp(b2).then(u1.cmp(u2)));

        // Keep first ImmuneOwnerUidsLimit
        let limit = ImmuneOwnerUidsLimit::<T>::get(netuid).into();
        if triples.len() > limit {
            triples.truncate(limit);
        }

        // Project to uid/hotkey tuple
        let mut immune_tuples: Vec<(u16, T::AccountId)> =
            triples.into_iter().map(|(_, uid, hk)| (uid, hk)).collect();

        // Insert subnet owner hotkey in the beginning of the list if valid and not
        // already present
        if let Ok(owner_hk) = SubnetOwnerHotkey::<T>::try_get(netuid)
            && let Some(owner_uid) = Uids::<T>::get(netuid, &owner_hk)
            && !immune_tuples.contains(&(owner_uid, owner_hk.clone()))
        {
            immune_tuples.insert(0, (owner_uid, owner_hk.clone()));
            if immune_tuples.len() > limit {
                immune_tuples.truncate(limit);
            }
        }

        immune_tuples
    }

    /// Determine which neuron to prune.
    pub fn get_neuron_to_prune(netuid: NetUid) -> Option<u16> {
        let n = Self::get_subnetwork_n(netuid);
        if n == 0 {
            return None;
        }

        let uid_keys: Vec<(u16, T::AccountId)> = (0..n)
            .filter_map(|uid| Some((uid, Keys::<T>::try_get(netuid, uid).ok()?)))
            .collect();
        let owner_ck = SubnetOwner::<T>::get(netuid);
        let immortal_hotkeys: sp_std::collections::btree_set::BTreeSet<_> =
            Self::immune_owner_tuples_from_keys(netuid, &owner_ck, &uid_keys)
                .into_iter()
                .map(|(_, hk)| hk)
                .collect();
        let emissions: Vec<AlphaBalance> = Emission::<T>::get(netuid);
        let current_block = Self::get_current_block_as_u64();
        let immunity_period = u64::from(Self::get_immunity_period(netuid));

        // Single pass:
        // - count current non‑immortal & non‑immune UIDs,
        // - track best non‑immune and best immune candidates separately.
        let mut free_count: u16 = 0;

        // (emission, reg_block, uid)
        let mut best_non_immune: Option<(AlphaBalance, u64, u16)> = None;
        let mut best_immune: Option<(AlphaBalance, u64, u16)> = None;

        for (uid, hk) in uid_keys {
            // Skip owner‑immortal hotkeys entirely.
            if immortal_hotkeys.contains(&hk) {
                continue;
            }

            let reg_block = Self::get_neuron_block_at_registration(netuid, uid);
            let is_immune = current_block.saturating_sub(reg_block) < immunity_period;
            let emission = emissions
                .get(usize::from(uid))
                .cloned()
                .unwrap_or(AlphaBalance::ZERO);

            // Helper to decide if (e, b, u) beats the current best.
            let consider = |best: &mut Option<(AlphaBalance, u64, u16)>| match best {
                None => *best = Some((emission, reg_block, uid)),
                Some((be, bb, bu)) => {
                    let better = if emission != *be {
                        emission < *be
                    } else if reg_block != *bb {
                        reg_block < *bb
                    } else {
                        uid < *bu
                    };
                    if better {
                        *best = Some((emission, reg_block, uid));
                    }
                }
            };

            if is_immune {
                consider(&mut best_immune);
            } else {
                free_count = free_count.saturating_add(1);
                consider(&mut best_non_immune);
            }
        }

        // No candidates left after filtering out owner‑immortal hotkeys.
        if best_non_immune.is_none() && best_immune.is_none() {
            return None;
        }

        // Safety floor for non‑immortal & non‑immune UIDs.
        let min_free: u16 = Self::get_min_non_immune_uids(netuid);
        let can_prune_non_immune = free_count > min_free;

        // Prefer non‑immune if allowed; otherwise fall back to immune.
        if can_prune_non_immune && let Some((_, _, uid)) = best_non_immune {
            return Some(uid);
        }
        best_immune.map(|(_, _, uid)| uid)
    }

    /// Lowest-staked non-immune root member, or `None` if every seat is immune.
    ///
    /// Sibling of [`Self::get_neuron_to_prune`]: that helper uses emission and
    /// can fall back to an immune UID. Root admission uses stake, skips
    /// immune UIDs, and never falls back — the caller then fails with
    /// `NoNeuronIdAvailable`. Equal stake breaks by older
    /// `BlockAtRegistration`, then lower UID.
    pub fn get_root_neuron_to_prune() -> Option<u16> {
        let mut best: Option<(AlphaBalance, u64, u16)> = None;
        for (uid, hotkey) in Keys::<T>::iter_prefix(NetUid::ROOT) {
            if Self::get_neuron_is_immune(NetUid::ROOT, uid) {
                continue;
            }
            let stake = Self::get_stake_for_hotkey_on_subnet(&hotkey, NetUid::ROOT);
            let reg_block = Self::get_neuron_block_at_registration(NetUid::ROOT, uid);
            let better = match best {
                None => true,
                Some((best_stake, best_block, best_uid)) => {
                    if stake != best_stake {
                        stake < best_stake
                    } else if reg_block != best_block {
                        reg_block < best_block
                    } else {
                        uid < best_uid
                    }
                }
            };
            if better {
                best = Some((stake, reg_block, uid));
            }
        }
        best.map(|(_, _, uid)| uid)
    }

    /// Determine whether the given hash satisfies the given difficulty.
    /// The test is done by multiplying the two together. If the product
    /// overflows the bounds of U256, then the product (and thus the hash)
    /// was too high.
    pub fn hash_meets_difficulty(hash: &H256, difficulty: U256) -> bool {
        let bytes: &[u8] = hash.as_bytes();
        let num_hash: U256 = U256::from_little_endian(bytes);
        let (value, overflowed) = num_hash.overflowing_mul(difficulty);

        log::trace!(
            target: LOG_TARGET,
            "Difficulty: hash: {hash:?}, hash_bytes: {bytes:?}, hash_as_num: {num_hash:?}, difficulty: {difficulty:?}, value: {value:?} overflowed: {overflowed:?}"
        );
        !overflowed
    }

    #[allow(clippy::expect_used)]
    pub fn get_block_hash_from_u64(block_number: u64) -> H256 {
        let block_number: BlockNumberFor<T> = TryInto::<BlockNumberFor<T>>::try_into(block_number)
            .ok()
            .expect("convert u64 to block number.");
        let block_hash_at_number: <T as frame_system::Config>::Hash =
            system::Pallet::<T>::block_hash(block_number);
        let vec_hash: Vec<u8> = block_hash_at_number.as_ref().to_vec();
        let deref_vec_hash: &[u8] = &vec_hash; // c: &[u8]
        let real_hash: H256 = H256::from_slice(deref_vec_hash);

        log::trace!(
            target: LOG_TARGET,
            "block_number: {block_number:?}, vec_hash: {vec_hash:?}, real_hash: {real_hash:?}"
        );

        real_hash
    }

    pub fn hash_to_vec(hash: H256) -> Vec<u8> {
        let hash_as_bytes: &[u8] = hash.as_bytes();
        let hash_as_vec: Vec<u8> = hash_as_bytes.to_vec();
        hash_as_vec
    }

    pub fn hash_block_and_hotkey(block_hash_bytes: &[u8; 32], hotkey: &T::AccountId) -> H256 {
        let binding = hotkey.encode();
        // Safe because Substrate guarantees that all AccountId types are at least 32 bytes
        let (hotkey_bytes, _) = binding.split_at(32);
        let mut full_bytes = [0u8; 64];
        let (first_half, second_half) = full_bytes.split_at_mut(32);
        first_half.copy_from_slice(block_hash_bytes);
        second_half.copy_from_slice(hotkey_bytes);
        let keccak_256_seal_hash_vec: [u8; 32] = keccak_256(&full_bytes[..]);

        H256::from_slice(&keccak_256_seal_hash_vec)
    }

    pub fn hash_hotkey_to_u64(hotkey: &T::AccountId) -> u64 {
        let binding = hotkey.encode();
        let (hotkey_bytes, _) = binding.split_at(32);
        let mut full_bytes = [0u8; 64];
        // Copy the hotkey_bytes into the first half of full_bytes
        full_bytes[..32].copy_from_slice(hotkey_bytes);
        let keccak_256_seal_hash_vec: [u8; 32] = keccak_256(&full_bytes[..]);
        let hash_u64: u64 = u64::from_le_bytes(
            keccak_256_seal_hash_vec[0..8]
                .try_into()
                .unwrap_or_default(),
        );
        hash_u64
    }

    pub fn create_seal_hash(block_number_u64: u64, nonce_u64: u64, hotkey: &T::AccountId) -> H256 {
        let nonce = nonce_u64.to_le_bytes();
        let block_hash_at_number: H256 = Self::get_block_hash_from_u64(block_number_u64);
        let block_hash_bytes: &[u8; 32] = block_hash_at_number.as_fixed_bytes();
        let binding = Self::hash_block_and_hotkey(block_hash_bytes, hotkey);
        let block_and_hotkey_hash_bytes: &[u8; 32] = binding.as_fixed_bytes();

        let mut full_bytes = [0u8; 40];
        let (first_chunk, second_chunk) = full_bytes.split_at_mut(8);
        first_chunk.copy_from_slice(&nonce);
        second_chunk.copy_from_slice(block_and_hotkey_hash_bytes);
        let sha256_seal_hash_vec: [u8; 32] = sha2_256(&full_bytes[..]);
        let keccak_256_seal_hash_vec: [u8; 32] = keccak_256(&sha256_seal_hash_vec);
        let seal_hash: H256 = H256::from_slice(&keccak_256_seal_hash_vec);

        log::trace!(
            "\n hotkey:{hotkey:?} \nblock_number: {block_number_u64:?}, \nnonce_u64: {nonce_u64:?}, \nblock_hash: {block_hash_at_number:?}, \nfull_bytes: {full_bytes:?}, \nsha256_seal_hash_vec: {sha256_seal_hash_vec:?},  \nkeccak_256_seal_hash_vec: {keccak_256_seal_hash_vec:?}, \nseal_hash: {seal_hash:?}"
        );

        seal_hash
    }

    /// Helper function for creating nonce and work.
    pub fn create_work_for_block_number(
        netuid: NetUid,
        block_number: u64,
        start_nonce: u64,
        hotkey: &T::AccountId,
    ) -> (u64, Vec<u8>) {
        let difficulty: U256 = Self::get_difficulty(netuid);
        let mut nonce: u64 = start_nonce;
        let mut work: H256 = Self::create_seal_hash(block_number, nonce, hotkey);
        while !Self::hash_meets_difficulty(&work, difficulty) {
            nonce.saturating_inc();
            work = Self::create_seal_hash(block_number, nonce, hotkey);
        }
        let vec_work: Vec<u8> = Self::hash_to_vec(work);
        (nonce, vec_work)
    }

    /// Updates burn and PoW admission prices using their shared demand controller.
    ///
    /// Behavior:
    /// * Each non-genesis block: both prices decay by the shared per-block factor `f`,
    ///   where `f ^ BurnHalfLife = 1/2`.
    /// * Burn uses [`MinBurn`, `MaxBurn`]; PoW uses [`MinDifficulty`, `MaxDifficulty`].
    ///
    #[cfg(test)]
    pub fn update_registration_prices_for_networks() {
        Self::update_registration_prices_for(&Self::get_all_subnet_netuids());
    }

    pub(crate) fn update_registration_prices_for(netuids: &[NetUid]) {
        let current_block: u64 = Self::get_current_block_as_u64();

        // Reset per-block registrations counter for the new block.
        let _ = RegistrationsThisBlock::<T>::clear(u32::MAX, None);

        let decay_active = current_block > 1;
        let mut last_factor: Option<(u16, u64)> = None;
        let mut factor_cache: Vec<(u16, u64)> = Vec::new();

        for &netuid in netuids {
            // --- 1) Apply continuous per-block decay.
            let burn_u64: u64 = Self::get_burn(netuid).into();
            let min_burn_u64: u64 = Self::get_min_burn(netuid).into();
            let max_burn_u64: u64 = Self::get_max_burn(netuid).into();
            let burn_needs_decay = burn_u64 > min_burn_u64 && min_burn_u64 < max_burn_u64;

            let difficulty_state = if !netuid.is_root() {
                let difficulty = Difficulty::<T>::get(netuid);
                let (min, max) = Self::pow_difficulty_bounds(netuid);
                let needs_decay = difficulty > min && min < max;
                Some((difficulty, min, max, needs_decay))
            } else {
                None
            };
            let diff_needs_decay = difficulty_state.is_some_and(|(_, _, _, needs)| needs);

            let factor = if decay_active && (burn_needs_decay || diff_needs_decay) {
                let half_life: u16 = BurnHalfLife::<T>::get(netuid);
                (half_life > 0).then(|| {
                    Self::cached_decay_factor_q32(half_life, &mut last_factor, &mut factor_cache)
                })
            } else {
                None
            };

            let new_burn_u64 =
                Self::decayed_registration_price(burn_u64, min_burn_u64, max_burn_u64, factor);

            // PoW and burn consume the same UID capacity and share demand
            // parameters. Root remains burn-only. Keep prices responsive even
            // while PoW admission is disabled, so enabling it cannot reset demand.
            if let Some((difficulty, min, max, _)) = difficulty_state {
                let new_difficulty = Self::decayed_registration_price(difficulty, min, max, factor);
                if new_difficulty != difficulty {
                    Self::set_difficulty(netuid, new_difficulty);
                }
            }

            if new_burn_u64 != burn_u64 {
                Self::set_burn(netuid, TaoBalance::from(new_burn_u64));
            }

            // --- 2) Root keeps interval-based admission, so reset that counter once per
            // root tempo. Root never runs an epoch, so its `LastEpochBlock` anchor does not
            // advance and `should_run_epoch` cannot be used here: it would reset the counter
            // every block and leave the interval cap inert. A zero tempo resets every block.
            if netuid.is_root() {
                let tempo = u64::from(Tempo::<T>::get(netuid));
                if current_block.checked_rem(tempo).is_none_or(|rem| rem == 0) {
                    Self::set_registrations_this_interval(netuid, 0);
                }
            }
        }
    }

    fn cached_decay_factor_q32(
        half_life: u16,
        last_factor: &mut Option<(u16, u64)>,
        factor_cache: &mut Vec<(u16, u64)>,
    ) -> u64 {
        if let Some((cached_hl, cached_f)) = *last_factor
            && cached_hl == half_life
        {
            return cached_f;
        }
        if let Ok(idx) = factor_cache.binary_search_by_key(&half_life, |&(hl, _)| hl)
            && let Some(&(_, cached_f)) = factor_cache.get(idx)
        {
            *last_factor = Some((half_life, cached_f));
            return cached_f;
        }
        let factor = Self::decay_factor_q32(half_life);
        if let Some((prev_hl, prev_f)) = *last_factor {
            if factor_cache.is_empty() {
                factor_cache.push((prev_hl, prev_f));
            }
            if let Err(pos) = factor_cache.binary_search_by_key(&half_life, |&(hl, _)| hl) {
                factor_cache.insert(pos, (half_life, factor));
            }
        }
        *last_factor = Some((half_life, factor));
        factor
    }

    pub fn get_commit_burn(
        netuid: NetUid,
        mecid: subtensor_runtime_common::MechId,
        channel: u8,
    ) -> Option<pallet_commitments::CommitBurnParameters> {
        if !Self::if_subnet_exist(netuid) || Self::ensure_mechanism_exists(netuid, mecid).is_err() {
            return None;
        }
        let index = Self::get_mechanism_storage_index(netuid, mecid);
        let mut config = pallet_commitments::CommitBurnConfig::<T>::get((index, channel))?;
        if !config.enabled {
            return None;
        }
        let current_block = Self::get_current_block_as_u64();
        let elapsed = current_block.saturating_sub(config.last_update_block);
        if elapsed > 0 && config.half_life > 0 {
            let mut factor = Self::decay_factor_q32(config.half_life);
            let mut result = 1u64 << 32;
            let mut power = elapsed;
            while power > 0 {
                if power & 1 == 1 {
                    result = Self::mul_by_q32(result, factor);
                }
                power >>= 1;
                if power > 0 {
                    factor = Self::mul_by_q32(factor, factor);
                }
            }
            let factor = result;
            config.burn = TaoBalance::from(Self::decayed_registration_price(
                config.burn.into(),
                config.min_burn.into(),
                config.max_burn.into(),
                Some(factor),
            ));
            config.last_update_block = current_block;
        }
        Some(config)
    }

    pub fn bump_registration_price_after_registration(netuid: NetUid) {
        let mult: U64F64 = BurnIncreaseMult::<T>::get(netuid).max(U64F64::saturating_from_num(1));
        let burn_u64: u64 = Self::get_burn(netuid).into();
        let min_burn_u64: u64 = Self::get_min_burn(netuid).into();
        let max_burn_u64: u64 = Self::get_max_burn(netuid).into();

        let new_burn_u64 =
            Self::bumped_registration_price(burn_u64, min_burn_u64, max_burn_u64, mult);
        Self::set_burn(netuid, TaoBalance::from(new_burn_u64));
    }

    /// PoW admissions increase only PoW difficulty; burn demand is independent.
    pub fn bump_pow_difficulty_after_registration(netuid: NetUid) {
        if netuid.is_root() {
            return;
        }
        let mult = BurnIncreaseMult::<T>::get(netuid).max(U64F64::saturating_from_num(1));
        let (min, max) = Self::pow_difficulty_bounds(netuid);
        let stored_difficulty = Difficulty::<T>::get(netuid);
        let difficulty = stored_difficulty.max(min).min(max);
        let next = Self::bumped_registration_price(difficulty, min, max, mult);
        if next != stored_difficulty {
            Self::set_difficulty(netuid, next);
        }
    }

    fn decayed_registration_price(value: u64, min: u64, max: u64, factor: Option<u64>) -> u64 {
        if min >= max || (value <= min && factor.is_none_or(|f| f <= (1u64 << 32))) {
            return min.min(max);
        }
        factor
            .map_or(value, |factor| Self::mul_by_q32(value, factor))
            .max(min)
            .min(max)
    }

    fn bumped_registration_price(value: u64, min: u64, max: u64, mult: U64F64) -> u64 {
        U64F64::saturating_from_num(value)
            .saturating_mul(mult)
            .saturating_to_num::<u64>()
            .max(min)
            .min(max)
    }

    fn pow_difficulty_bounds(netuid: NetUid) -> (u64, u64) {
        let min = Self::get_min_difficulty(netuid).max(1);
        // An owner-controlled ceiling cannot bypass the team's minimum.
        (min, Self::get_max_difficulty(netuid).max(min))
    }

    /// Enforce configured bounds during admission as well as block updates.
    pub fn effective_pow_difficulty(netuid: NetUid) -> u64 {
        let (min, max) = Self::pow_difficulty_bounds(netuid);
        Difficulty::<T>::get(netuid).max(min).min(max)
    }
}
