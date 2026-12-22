//! What the hub of the canonical rails does in staking: [`RailsStaking`] over this pallet.
//!
//! The hub's vault for a subnet is an ordinary coldkey that stakes at the subnet's index
//! hotkey. Every method here runs the code of the extrinsic an account would sign, with the
//! vault as the signer: the same validation, the same AMM, the same accounting.
//!
//! Staking keeps the existential deposit in the coldkey that pays. The first stake or spend
//! of a vault therefore uses that much less than it was given, once, and the hub measures
//! what a call did by the change of the vault's stake or balance rather than by what it
//! asked for.
//!
//! The hub's vault for a validator basket stakes TAO on root at the basket's validators.
//! Root has no pool: a stake and an unstake there move TAO one for one. What the stake
//! earns is a part of each validator's basket (the fund that the validator's root
//! dividends build), and a claim sells that part for TAO and stakes it. Child keys do not
//! exist on root, so a basket cannot lend its stake through an index hotkey as a subnet's
//! vault does: it stakes at each validator directly.

use frame_support::weights::Weight;
use frame_system::RawOrigin;
#[cfg(feature = "runtime-benchmarks")]
use sp_runtime::traits::AccountIdConversion;
use subtensor_runtime_common::{
    AlphaBalance, GammaBalance, NetUid, TaoBalance,
    rails::{BASKET_MAX_STAKING_HOTKEYS, BridgedPayment, RailsStaking, RootClaim, SubnetStatus},
};
#[cfg(feature = "runtime-benchmarks")]
use subtensor_swap_interface::SwapHandler;

use super::*;
use crate::weights::WeightInfo;

impl<T: Config> Pallet<T> {
    /// What [`RailsStaking::claim_root`] reads on top of the claim itself: the record of
    /// what the vault claimed at the validator, before the claim and after it.
    fn claim_mark_reads() -> Weight {
        T::DbWeight::get().reads(2)
    }
}

impl<T: Config> RailsStaking<T::AccountId> for Pallet<T> {
    fn subnet_status(netuid: NetUid) -> SubnetStatus {
        // Root has no alpha: staking there is holding TAO.
        if netuid.is_root() {
            SubnetStatus::Absent
        } else if Self::if_subnet_exist(netuid) {
            SubnetStatus::Live {
                generation: RegisteredSubnetCounter::<T>::get(netuid),
            }
        } else if DissolveCleanupQueue::<T>::get().contains(&netuid) {
            // The netuid cannot be registered again before its cleanup, which pays the
            // stake out, has finished.
            SubnetStatus::Dissolving
        } else {
            SubnetStatus::Absent
        }
    }

    fn subnet_name(netuid: NetUid) -> Option<Vec<u8>> {
        SubnetIdentitiesV3::<T>::get(netuid).map(|identity| identity.subnet_name)
    }

    fn subnet_registered_at(netuid: NetUid) -> u64 {
        NetworkRegisteredAt::<T>::get(netuid)
    }

    fn pool_reserves(netuid: NetUid) -> (TaoBalance, AlphaBalance) {
        (SubnetTAO::<T>::get(netuid), SubnetAlphaIn::<T>::get(netuid))
    }

    fn netuid_bound() -> u16 {
        SubnetLimit::<T>::get()
            .max(TotalNetworks::<T>::get())
            .saturating_add(1)
    }

    fn open_index(netuid: NetUid, vault: &T::AccountId) -> DispatchResult {
        Self::do_open_index(netuid, vault)
    }

    fn open_tao_index(vault: &T::AccountId) -> DispatchResult {
        Self::do_open_tao_index(vault)
    }

    fn identity_name(hotkey: &T::AccountId) -> Option<Vec<u8>> {
        let owner = Owner::<T>::try_get(hotkey).ok()?;
        IdentitiesV2::<T>::get(owner)
            .map(|identity| identity.name)
            .filter(|name| !name.is_empty())
    }

    fn staked(vault: &T::AccountId, netuid: NetUid) -> AlphaBalance {
        Self::get_stake_for_hotkey_and_coldkey_on_subnet(&Self::index_hotkey(netuid), vault, netuid)
    }

    fn stake(
        vault: &T::AccountId,
        netuid: NetUid,
        tao: TaoBalance,
    ) -> Result<AlphaBalance, DispatchError> {
        let before = Self::staked(vault, netuid);
        Self::do_add_stake(
            RawOrigin::Signed(vault.clone()).into(),
            Self::index_hotkey(netuid),
            netuid,
            tao,
        )?;
        Ok(Self::staked(vault, netuid).saturating_sub(before))
    }

    fn unstake(
        vault: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
    ) -> Result<TaoBalance, DispatchError> {
        // `do_remove_stake` lowers a request to what is staked. The hub asked for an exact
        // amount and must not be paid for less.
        ensure!(
            alpha <= Self::staked(vault, netuid),
            Error::<T>::NotEnoughStakeToWithdraw
        );
        let before = Self::get_coldkey_balance(vault);
        Self::do_remove_stake(
            RawOrigin::Signed(vault.clone()).into(),
            Self::index_hotkey(netuid),
            netuid,
            alpha,
        )?;
        Ok(Self::get_coldkey_balance(vault).saturating_sub(before))
    }

    fn spend_at_service(
        funder: &T::AccountId,
        netuid: NetUid,
        service: &T::AccountId,
        tao: TaoBalance,
        tao_usd_price_cap: u64,
        payment: BridgedPayment<T::AccountId>,
    ) -> Result<(AlphaBalance, GammaBalance), DispatchError> {
        Self::do_spend_tao_at_service(funder, netuid, service, tao, tao_usd_price_cap, payment)
            .map(|(_, alpha, gamma)| (alpha, gamma))
    }

    fn is_root_validator(validator: &T::AccountId) -> bool {
        Self::is_hotkey_registered_on_network(NetUid::ROOT, validator)
    }

    fn root_validators() -> Vec<(u16, T::AccountId)> {
        Keys::<T>::iter_prefix(NetUid::ROOT).collect()
    }

    fn root_validators_weight() -> Weight {
        // Root has at most `SubnetworkN` uids, which the root's own limit bounds.
        let uids = u64::from(Self::get_max_allowed_uids(NetUid::ROOT));
        T::DbWeight::get().reads(uids.saturating_add(1))
    }

    fn root_staked(vault: &T::AccountId, validator: &T::AccountId) -> TaoBalance {
        // Stake on root is TAO.
        Self::get_stake_for_hotkey_and_coldkey_on_subnet(validator, vault, NetUid::ROOT)
            .to_u64()
            .into()
    }

    fn min_root_stake() -> TaoBalance {
        DefaultMinStake::<T>::get()
    }

    fn stake_root(
        vault: &T::AccountId,
        validator: &T::AccountId,
        tao: TaoBalance,
    ) -> Result<TaoBalance, DispatchError> {
        let before = Self::root_staked(vault, validator);
        Self::do_add_stake(
            RawOrigin::Signed(vault.clone()).into(),
            validator.clone(),
            NetUid::ROOT,
            tao,
        )?;
        Ok(Self::root_staked(vault, validator).saturating_sub(before))
    }

    fn unstake_root(
        vault: &T::AccountId,
        validator: &T::AccountId,
        tao: TaoBalance,
    ) -> Result<TaoBalance, DispatchError> {
        // `do_remove_stake` lowers a request to what is staked. The hub asked for an exact
        // amount and must not be paid for less.
        ensure!(
            tao <= Self::root_staked(vault, validator),
            Error::<T>::NotEnoughStakeToWithdraw
        );
        let before = Self::get_coldkey_balance(vault);
        Self::do_remove_stake(
            RawOrigin::Signed(vault.clone()).into(),
            validator.clone(),
            NetUid::ROOT,
            tao.to_u64().into(),
        )?;
        // The vault is a nominator here. If the unstake left less than the smallest
        // nomination, `do_remove_stake` unstaked that rest too: it is in the balance.
        Ok(Self::get_coldkey_balance(vault).saturating_sub(before))
    }

    fn claim_root(
        vault: &T::AccountId,
        validator: &T::AccountId,
    ) -> Result<RootClaim, (DispatchError, Weight)> {
        let declared = Self::claim_root_weight(validator);
        let marks = Self::claim_mark_reads();
        // The pallet's record of the fund shares that the vault has claimed at the
        // validator. A claim that is carried out moves it by the shares that it used up,
        // which are more than none. A claim that is not carried out leaves it as it is.
        let claimed = BasketClaimed::<T>::get(validator, vault);
        // The claim of the extrinsic, signed by the vault: it stakes what it realizes on
        // root at the validator, for the vault.
        match Self::claim_root_with_hotkey(
            RawOrigin::Signed(vault.clone()).into(),
            validator.clone(),
        ) {
            Ok(post) => Ok(RootClaim {
                weight: post
                    .actual_weight
                    .map_or(declared, |used| used.saturating_add(marks)),
                used_up: BasketClaimed::<T>::get(validator, vault) != claimed,
            }),
            Err(failure) => Err((
                failure.error,
                failure
                    .post_info
                    .actual_weight
                    .map_or(declared, |used| used.saturating_add(marks)),
            )),
        }
    }

    fn claim_root_weight(validator: &T::AccountId) -> Weight {
        Self::root_claim_hotkey_declared_weight_for(validator)
            .saturating_add(Self::claim_mark_reads())
    }

    fn take_dissolved_tao(netuid: NetUid) -> TaoBalance {
        RailsDissolvedTao::<T>::take(netuid)
    }

    fn is_unused(account: &T::AccountId) -> bool {
        Self::is_unused_account(account)
    }

    fn unstake_walk_bound() -> Weight {
        // With the read of the list's length, as `unstake_walk_weight` has it: the bound
        // is no less than that weight for a list within the cap.
        Self::staking_hotkeys_walk_weight(u64::from(BASKET_MAX_STAKING_HOTKEYS))
            .saturating_add(T::DbWeight::get().reads(1))
    }

    fn unstake_walk_weight(vault: &T::AccountId, more: u32) -> Weight {
        let entries = StakingHotkeys::<T>::decode_len(vault).unwrap_or(0) as u64;
        // The list grows no further than its cap. One that is at its cap or longer does
        // not grow at all.
        let cap = u64::from(Self::max_staking_hotkeys(vault));
        let grown = entries
            .saturating_add(u64::from(more))
            .min(cap)
            .max(entries);
        // One read for the length, which this function itself does.
        Self::staking_hotkeys_walk_weight(grown).saturating_add(T::DbWeight::get().reads(1))
    }

    fn root_leg_weight() -> Weight {
        <T as Config>::WeightInfo::add_stake().max(<T as Config>::WeightInfo::remove_stake())
    }

    fn open_index_weight() -> Weight {
        // Opening reads the subnet, the length of the chain's longest list of parents, the
        // owner, the owner's hotkeys, the length of the list of hotkeys that the owner
        // stakes at, and the list of index subnets. It writes the owner, those hotkeys,
        // the take and that list. Then it sets the children: a refresh.
        Self::index_refresh_weight()
            .saturating_add(Self::hotkey_owner_policy_weight())
            .saturating_add(T::DbWeight::get().reads_writes(6, 4))
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn benchmark_subnet(index: u16) -> NetUid {
        const TAO: u64 = 1_000_000_000;
        let netuid = NetUid::from(index.saturating_add(1));
        if !Self::if_subnet_exist(netuid) {
            Self::init_new_network(netuid, 360);
        }
        // The subnet's pool trades, and its account holds the TAO that an unstake pays.
        SubtokenEnabled::<T>::insert(netuid, true);
        FirstEmissionBlockNumber::<T>::insert(netuid, 0);
        SubnetTAO::<T>::insert(netuid, TaoBalance::from(10_000 * TAO));
        SubnetAlphaIn::<T>::insert(netuid, AlphaBalance::from(20_000 * TAO));
        if let Some(account) = Self::get_subnet_account_id(netuid) {
            let tao = TaoBalance::from(10_000 * TAO);
            let _ = Self::spend_tao(&account, Self::mint_tao(tao), tao);
        }
        // Gamma mints on the subnet, at a TAO price of 400 dollars that was fed now.
        GammaEnabled::<T>::put(true);
        SubnetGammaEnabled::<T>::insert(netuid, true);
        SubnetGammaPrice::<T>::insert(netuid, T::SwapInterface::current_alpha_price(netuid));
        TaoUsdPrice::<T>::put(TaoUsdPriceState {
            accepted: 400 * TAO,
            feed: 400 * TAO,
            fed_at: Self::get_current_block_as_u64(),
        });
        netuid
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn benchmark_service(netuid: NetUid) -> T::AccountId {
        let service: T::AccountId =
            T::SubtensorPalletId::get().into_sub_account_truncating((*b"svc/", netuid));
        let url = BoundedVec::truncate_from(vec![b'a'; crate::MAX_SERVICE_URL_LEN as usize]);
        Services::<T>::insert(netuid, &service, ServiceInfo { url });
        service
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn benchmark_root_validator(index: u16) -> T::AccountId {
        if !Self::if_subnet_exist(NetUid::ROOT) {
            Self::init_new_network(NetUid::ROOT, 1);
        }
        SubtokenEnabled::<T>::insert(NetUid::ROOT, true);
        FirstEmissionBlockNumber::<T>::insert(NetUid::ROOT, 1);
        let pallet = T::SubtensorPalletId::get();
        let hotkey: T::AccountId = pallet.into_sub_account_truncating((*b"rtv/", index));
        let coldkey: T::AccountId = pallet.into_sub_account_truncating((*b"rtc/", index));
        if !Uids::<T>::contains_key(NetUid::ROOT, &hotkey) {
            let _ = Self::create_account_if_non_existent(&coldkey, &hotkey);
            Self::append_neuron(NetUid::ROOT, &hotkey, Self::get_current_block_as_u64());
        }
        hotkey
    }
}
