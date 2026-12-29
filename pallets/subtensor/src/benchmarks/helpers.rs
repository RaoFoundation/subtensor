use super::*;
use crate::staking::index_hotkey::{
    MAX_INDEX_CANDIDATES, MAX_INDEX_CHILDREN, MAX_INDEX_SUBNETS, MAX_LEGACY_PARENTS,
};
use crate::staking::set_children::MAX_PARENTS_PER_CHILD;
use crate::subnets::leasing::LeaseId;

/// Exercise both beneficiary/proxy replacement and a destination share merge.
pub(super) fn seed_coldkey_lease<T: Config>(
    netuid: NetUid,
    lease_id: LeaseId,
    old_coldkey: &T::AccountId,
    new_coldkey: &T::AccountId,
) {
    let lease_coldkey: T::AccountId = account("lease_coldkey", lease_id, 0);
    let lease_hotkey: T::AccountId = account("lease_hotkey", lease_id, 0);
    add_balance_to_coldkey_account::<T>(&lease_coldkey, TaoBalance::from(1_000_000_000_000_u64));
    assert_ok!(T::ProxyInterface::add_lease_beneficiary_proxy(
        &lease_coldkey,
        old_coldkey
    ));
    SubnetUidToLeaseId::<T>::insert(netuid, lease_id);
    SubnetLeases::<T>::insert(
        lease_id,
        crate::subnets::leasing::SubnetLease {
            beneficiary: old_coldkey.clone(),
            coldkey: lease_coldkey,
            hotkey: lease_hotkey,
            emissions_share: Percent::from_percent(30),
            end_block: None,
            netuid,
            cost: TaoBalance::ZERO,
        },
    );
    let share = U64F64::from_num(0.25);
    SubnetLeaseShares::<T>::insert(lease_id, old_coldkey, share);
    SubnetLeaseShares::<T>::insert(lease_id, new_coldkey, share);
}

/// Seed the default maximum number of leased subnets so coldkey-swap weights
/// include every lease entitlement and beneficiary/proxy migration.
pub(super) fn seed_coldkey_swap_leases<T: Config>(
    first_netuid: NetUid,
    old_coldkey: &T::AccountId,
    new_coldkey: &T::AccountId,
) {
    let lease_count = DefaultSubnetLimit::<T>::get();
    assert!(lease_count > 0, "coldkey swap benchmark requires a subnet");

    for lease_index in 0..lease_count {
        let netuid = if lease_index == 0 {
            first_netuid
        } else {
            NetUid::from(lease_index.saturating_add(1))
        };
        NetworksAdded::<T>::insert(netuid, true);
        seed_coldkey_lease::<T>(netuid, LeaseId::from(lease_index), old_coldkey, new_coldkey);
    }
}

pub(super) fn seed_swap_reserves<T: Config>(netuid: NetUid) {
    let _ = Pallet::<T>::start_flow();
    Pallet::<T>::init_flow(netuid);
    let tao_reserve = TaoBalance::from(150_000_000_000_u64);
    let alpha_in = AlphaBalance::from(100_000_000_000_u64);
    set_reserves::<T>(netuid, tao_reserve, alpha_in);
}

pub(super) fn set_reserves<T: Config>(
    netuid: NetUid,
    tao_reserve: TaoBalance,
    alpha_in: AlphaBalance,
) {
    SubnetTAO::<T>::insert(netuid, tao_reserve);
    SubnetAlphaIn::<T>::insert(netuid, alpha_in);
}

pub(super) fn benchmark_registration_burn() -> TaoBalance {
    TaoBalance::from(1_000_000)
}

pub(super) fn add_balance_to_coldkey_account<T: Config>(coldkey: &T::AccountId, tao: TaoBalance) {
    let credit = Subtensor::<T>::mint_tao(tao);
    let _ = Subtensor::<T>::spend_tao(coldkey, credit, tao).unwrap();
}

/// A subnet that can mint gamma this block: a pool, its subtoken and gamma enabled, the gamma
/// price at spot, and a fresh TAO/USD feed of 400 dollars per TAO.
pub(super) fn setup_gamma_subnet<T: Config>(netuid: NetUid) {
    Subtensor::<T>::init_new_network(netuid, 1);
    SubtokenEnabled::<T>::insert(netuid, true);
    seed_swap_reserves::<T>(netuid);
    GammaEnabled::<T>::put(true);
    SubnetGammaEnabled::<T>::insert(netuid, true);
    SubnetGammaPrice::<T>::insert(netuid, T::SwapInterface::current_alpha_price(netuid));
    let now = Subtensor::<T>::get_current_block_as_u64();
    TaoUsdPrice::<T>::put(TaoUsdPriceState {
        accepted: 400_000_000_000,
        feed: 400_000_000_000,
        fed_at: now,
    });
}

/// Opens `count` gamma deposits of `coldkey` on `netuid`, each holding `balance` under
/// `daily_spend_cap` with a full bucket, and returns their hotkeys.
pub(super) fn seed_gamma_deposits<T: Config>(
    netuid: NetUid,
    coldkey: &T::AccountId,
    seed: u32,
    count: u32,
    balance: u64,
    daily_spend_cap: Option<GammaBalance>,
) -> Vec<T::AccountId> {
    let now = Subtensor::<T>::get_current_block_as_u64();
    (0..count)
        .map(|index| {
            let hotkey: T::AccountId = account("gamma_hot", seed, index);
            GammaDeposits::<T>::insert(
                netuid,
                &hotkey,
                GammaDeposit {
                    coldkey: coldkey.clone(),
                    balance: balance.into(),
                    daily_spend_cap: daily_spend_cap.map(|cap| GammaDailySpendCap {
                        cap,
                        bucket: (cap, now),
                    }),
                },
            );
            ColdkeyGammaHotkeys::<T>::mutate(netuid, coldkey, |hotkeys| {
                hotkeys.try_push(hotkey.clone()).unwrap()
            });
            hotkey
        })
        .collect()
}

/// Seed a standing collateral row and keep the coldkey index in sync.
pub(super) fn seed_miner_collateral_position<T: Config>(
    netuid: NetUid,
    hotkey: &T::AccountId,
    coldkey: &T::AccountId,
    locked: AlphaBalance,
) {
    MinerCollateral::<T>::insert(
        (netuid, hotkey, coldkey),
        MinerCollateralState {
            locked,
            drain_ratio: U64F64::saturating_from_num(1),
            min_locked: AlphaBalance::ZERO,
            earned: AlphaBalance::ZERO,
        },
    );
    let aggregate = ColdkeyMinerCollateral::<T>::get(netuid, coldkey).saturating_add(locked);
    ColdkeyMinerCollateral::<T>::insert(netuid, coldkey, aggregate);
    ColdkeyCollateralHotkeys::<T>::mutate(netuid, coldkey, |hotkeys| {
        if !hotkeys.contains(hotkey) {
            hotkeys
                .try_push(hotkey.clone())
                .expect("benchmark collateral index within MAX_COLDKEY_COLLATERAL_HOTKEYS");
        }
    });
}

/// This helper funds an account with:
/// - 2x burn fee
/// - 100x DefaultMinStake
pub(super) fn fund_for_registration<T: Config>(netuid: NetUid, who: &T::AccountId) {
    let burn = Subtensor::<T>::get_burn(netuid);
    let min_stake = DefaultMinStake::<T>::get();

    let deposit = burn
        .saturating_mul(2.into())
        .saturating_add(min_stake.saturating_mul(100.into()));

    add_balance_to_coldkey_account::<T>(who, deposit.into());
}

pub(super) fn dense_benchmark_weights(uid_count: u16) -> Vec<(u16, u16)> {
    (0..uid_count)
        .map(|uid| (uid, u16::MAX))
        .collect::<Vec<_>>()
}

pub(super) fn seed_benchmark_neuron<T: Config>(
    netuid: NetUid,
    hotkey_label: &'static str,
    coldkey_label: &'static str,
    seed: u32,
    stake: AlphaBalance,
) -> (T::AccountId, T::AccountId) {
    let hotkey: T::AccountId = account(hotkey_label, seed, 1);
    let coldkey: T::AccountId = account(coldkey_label, seed, 2);

    assert_ok!(Subtensor::<T>::create_account_if_non_existent(
        &coldkey, &hotkey
    ));
    Subtensor::<T>::append_neuron(netuid, &hotkey, 0);
    Subtensor::<T>::increase_stake_for_hotkey_and_coldkey_on_subnet(
        &hotkey, &coldkey, netuid, stake,
    );

    (hotkey, coldkey)
}

pub(super) fn setup_full_subnet_registration_benchmark<T: Config>(
    netuid: NetUid,
    hotkey_label: &'static str,
    coldkey_label: &'static str,
) {
    let uid_count = DefaultMaxAllowedUids::<T>::get();
    assert!(
        uid_count > 0,
        "registration benchmark requires at least one subnet UID"
    );

    Subtensor::<T>::init_new_network(netuid, 1);
    SubtokenEnabled::<T>::insert(netuid, true);
    Subtensor::<T>::set_network_registration_allowed(netuid, true);
    Subtensor::<T>::set_max_allowed_uids(netuid, uid_count);
    Subtensor::<T>::set_max_registrations_per_block(netuid, uid_count);
    Subtensor::<T>::set_target_registrations_per_interval(netuid, uid_count);
    Subtensor::<T>::set_burn(netuid, benchmark_registration_burn());
    seed_swap_reserves::<T>(netuid);

    let netuid_index = NetUidStorageIndex::from(netuid);
    let dense_weights = dense_benchmark_weights(uid_count);

    for uid in 0..uid_count {
        seed_benchmark_neuron::<T>(
            netuid,
            hotkey_label,
            coldkey_label,
            u32::from(uid),
            AlphaBalance::ZERO,
        );
        Subtensor::<T>::set_validator_permit_for_uid(netuid, uid, true);
        Weights::<T>::insert(netuid_index, uid, dense_weights.clone());
        Bonds::<T>::insert(netuid_index, uid, dense_weights.clone());
    }

    assert_eq!(Subtensor::<T>::get_subnetwork_n(netuid), uid_count);
}

pub(super) fn setup_full_root_registration_benchmark<T: Config>() {
    Subtensor::<T>::init_new_network(NetUid::ROOT, 1);
    SubtokenEnabled::<T>::insert(NetUid::ROOT, true);
    Subtensor::<T>::set_network_registration_allowed(NetUid::ROOT, true);
    FirstEmissionBlockNumber::<T>::insert(NetUid::ROOT, 1);

    let root_validator_count = Subtensor::<T>::get_max_allowed_validators(NetUid::ROOT);
    assert!(
        root_validator_count > 0,
        "root registration benchmark requires at least one root validator"
    );

    Subtensor::<T>::set_max_allowed_uids(NetUid::ROOT, root_validator_count);
    // Seeded seats must be pruneable: `root_register` on a full senate
    // skips immune UIDs and fails with `NoNeuronIdAvailable` if none remain.
    Subtensor::<T>::set_immunity_period(NetUid::ROOT, 0);
    Subtensor::<T>::set_max_registrations_per_block(
        NetUid::ROOT,
        root_validator_count.saturating_add(1),
    );
    Subtensor::<T>::set_target_registrations_per_interval(
        NetUid::ROOT,
        root_validator_count.saturating_add(1),
    );

    let netuid_index = NetUidStorageIndex::from(NetUid::ROOT);
    let dense_weights = dense_benchmark_weights(root_validator_count);

    for uid in 0..root_validator_count {
        seed_benchmark_neuron::<T>(
            NetUid::ROOT,
            "root_register_existing_hot",
            "root_register_existing_cold",
            u32::from(uid),
            AlphaBalance::from(1_u64),
        );
        Subtensor::<T>::set_validator_permit_for_uid(NetUid::ROOT, uid, true);
        Weights::<T>::insert(netuid_index, uid, dense_weights.clone());
        Bonds::<T>::insert(netuid_index, uid, dense_weights.clone());
    }

    assert_eq!(
        Subtensor::<T>::get_subnetwork_n(NetUid::ROOT),
        root_validator_count
    );
}

/// Add a zero lock to a random hotkey just so that the lock records exist
pub(super) fn add_lock<T: Config>(coldkey: &T::AccountId, netuid: NetUid) {
    let hotkey: T::AccountId = account("RandomHotkey", 0, 999);
    Lock::<T>::insert(
        (coldkey, netuid, hotkey.clone()),
        LockState {
            locked_mass: AlphaBalance::ZERO,
            conviction: U64F64::from_num(0),
            last_update: 0,
        },
    );
    HotkeyLock::<T>::insert(
        netuid,
        hotkey,
        LockState {
            locked_mass: AlphaBalance::ZERO,
            conviction: U64F64::from_num(0),
            last_update: 0,
        },
    );
}

/// Give the block an author so the fee paths that pay the block author (`settle_alpha_fee_to_author`,
/// `settle_tao_fee_to_author`) take their `Some` branch and are measured.
///
/// The runtime's `AuthorshipProvider` is `BlockAuthorFromAura`: it reads the slot from the Aura
/// pre-runtime digest and indexes `Aura::Authorities` with it. Both are seeded here through
/// `frame_system` and the pallet's well-known storage key rather than a `pallet_aura::Config`
/// bound, because the pallet mock has no Aura pallet (its provider returns a fixed author).
/// The digest goes through `System::initialize`, which survives the benchmark framework's
/// `commit_db` where `deposit_log` does not. Returns the resolved author, funded above the
/// existential deposit so a fee transfer to it cannot fail on account creation.
pub(super) fn seed_block_author<T: Config>() -> T::AccountId {
    let authority: [u8; 32] = [7u8; 32];
    let authorities_key: Vec<u8> = [
        sp_io::hashing::twox_128(b"Aura"),
        sp_io::hashing::twox_128(b"Authorities"),
    ]
    .concat();
    frame_support::storage::unhashed::put(&authorities_key, &vec![authority]);

    let digest = sp_runtime::Digest {
        logs: vec![sp_runtime::DigestItem::PreRuntime(*b"aura", 0u64.encode())],
    };
    // `initialize` records `BlockHash[number - 1]`, which underflows at block 0. The mock and
    // the `cargo test` benchmark harness start there; real block production never does.
    let block_number: BlockNumberFor<T> =
        frame_system::Pallet::<T>::block_number().max(1u32.into());
    frame_system::Pallet::<T>::initialize(&block_number, &Default::default(), &digest);

    let author = T::AuthorshipProvider::author()
        .expect("benchmark block author must resolve after seeding the Aura digest");
    add_balance_to_coldkey_account::<T>(&author, TaoBalance::from(1_000_000_000_u64));
    author
}

pub(super) fn set_benchmark_block_number<T: Config>(block_number: u64) {
    let block_number: BlockNumberFor<T> = match block_number.try_into() {
        Ok(block_number) => block_number,
        Err(_) => panic!("benchmark block number must fit into BlockNumberFor<T>"),
    };

    frame_system::Pallet::<T>::set_block_number(block_number);
}

/// Seed a mainnet-like block_step state without measuring registration costs.
///
/// The measured block_step path iterates over subnets repeatedly: burn-price
/// updates, coinbase, moving prices, root proportion, pending children,
/// root dividend auto-claims, and root coldkey map population. Keep the setup
/// intentionally large so this hook benchmark reflects a 128-subnet mainnet
/// state instead of a one-subnet toy state.
///
pub(super) fn initialize_block_step_neuron_vectors<T: Config>(netuid: NetUid, count: u16) {
    let n = usize::from(count);
    let index = NetUidStorageIndex::from(netuid);
    SubnetworkN::<T>::insert(netuid, count);
    Active::<T>::insert(netuid, vec![true; n]);
    Emission::<T>::insert(netuid, vec![AlphaBalance::ZERO; n]);
    Consensus::<T>::insert(netuid, vec![PerU16::zero(); n]);
    Incentive::<T>::insert(index, vec![PerU16::zero(); n]);
    LastUpdate::<T>::insert(index, vec![6_999u64; n]);
    Dividends::<T>::insert(netuid, vec![PerU16::zero(); n]);
    ValidatorTrust::<T>::insert(netuid, vec![PerU16::zero(); n]);
    ValidatorPermit::<T>::insert(netuid, vec![false; n]);
    StakeWeight::<T>::insert(netuid, vec![0u16; n]);
}

pub(super) fn setup_pow_registration_benchmark<T: Config>()
-> (NetUid, T::AccountId, T::AccountId, [u8; 32]) {
    let netuid = NetUid::from(1);
    setup_full_subnet_registration_benchmark::<T>(netuid, "pow_existing_hot", "pow_existing_cold");
    let old_n = SubnetworkN::<T>::get(netuid);
    let n = crate::subnets::mechanism::NULL_UID_BUDGET;
    initialize_block_step_neuron_vectors::<T>(netuid, n);
    for uid in old_n..n {
        let hotkey: T::AccountId = account("pow_existing_hot", u32::from(uid), 0);
        let owner: T::AccountId = account("pow_existing_cold", u32::from(uid), 0);
        Owner::<T>::insert(&hotkey, owner);
        Keys::<T>::insert(netuid, uid, &hotkey);
        Uids::<T>::insert(netuid, &hotkey, uid);
        IsNetworkMember::<T>::insert(&hotkey, netuid, true);
        BlockAtRegistration::<T>::insert(netuid, uid, 0);
    }
    Subtensor::<T>::set_epoch_consensus(netuid, EpochConsensus::Null);
    Subtensor::<T>::set_max_allowed_uids(netuid, n);
    Subtensor::<T>::set_network_pow_registration_allowed(netuid, true);
    Subtensor::<T>::set_min_difficulty(netuid, 1);
    Subtensor::<T>::set_difficulty(netuid, 1);
    system::Pallet::<T>::set_block_number(2u32.into());
    let hash = <T as frame_system::Config>::Hash::decode(&mut &[1u8; 32][..])
        .expect("32-byte runtime hash");
    system::BlockHash::<T>::insert(BlockNumberFor::<T>::from(1u32), hash);
    // Include the maximal subnet-local ownership scan and immunity sort.
    let subnet_owner: T::AccountId = account("pow_subnet_owner", 0, 0);
    SubnetOwner::<T>::insert(netuid, &subnet_owner);
    for uid in 0..n {
        Owner::<T>::insert(Keys::<T>::get(netuid, uid), &subnet_owner);
    }
    ImmuneOwnerUidsLimit::<T>::insert(netuid, n - 1);
    let hotkey = account("pow_new_hot", 0, 0);
    let coldkey = account("pow_new_cold", 0, 0);
    let owned = (0..crate::MAX_STAKING_HOTKEYS - 1)
        .map(|index| account::<T::AccountId>("pow_owned", index, 0))
        .collect::<Vec<_>>();
    OwnedHotkeys::<T>::insert(&coldkey, &owned);
    StakingHotkeys::<T>::insert(&coldkey, owned);
    let work =
        *Subtensor::<T>::create_registration_seal(netuid, 1, 0, &hotkey, &coldkey).as_fixed_bytes();
    (netuid, hotkey, coldkey, work)
}

/// Only the runtime-capped number of subnet epochs are made due in the measured
/// block. Measure full-size Null epochs separately from legacy Yuma epochs;
/// ambient subnets remain at the legacy size. `MaxEpochsPerBlock` bounds both
/// modes. Include collateral settlement for every epoch-due miner.
pub(super) fn setup_block_step_benchmark<T: Config>(null_epochs: bool) {
    setup_block_step_benchmark_impl::<T>(null_epochs, true);
}

/// Diagnostic common case; the hook is charged using the shared/collateral case.
pub(super) fn setup_block_step_null_sole_owner_benchmark<T: Config>() {
    setup_block_step_benchmark_impl::<T>(true, false);
}

fn setup_block_step_benchmark_impl<T: Config>(null_epochs: bool, expensive_pools: bool) {
    const MAINNET_SUBNETS: u16 = 128;
    const MAINNET_NEURONS_PER_SUBNET: u16 = 256;
    const MAINNET_VALIDATORS_PER_SUBNET: u16 = 128;
    const TEMPO: u16 = 360;
    const CURRENT_BLOCK: u64 = 7_000;
    const SUBNET_TAO_RESERVE: u64 = 1_000_000_000_000_000;
    // Keep total alpha issuance below `TotalSupply`, otherwise coinbase returns
    // zero alpha emission and the burn/recycle/owner branches are not measured.
    // This still covers the 2,500 × 1 TAO-equivalent positions in a Null epoch.
    const SUBNET_ALPHA_RESERVE: u64 = 10_000_000_000_000;
    const VALIDATOR_ALPHA_STAKE: u64 = 1_000_000_000;

    set_benchmark_block_number::<T>(CURRENT_BLOCK);
    StakeThreshold::<T>::put(0u64);

    let max_epochs_this_block =
        u16::from(Subtensor::<T>::get_max_epochs_per_block()).min(MAINNET_SUBNETS);
    assert!(
        max_epochs_this_block > 0,
        "block_step benchmark requires MaxEpochsPerBlock > 0"
    );

    let dense_weights = (0..MAINNET_NEURONS_PER_SUBNET)
        .map(|dest_uid| (dest_uid, u16::MAX))
        .collect::<Vec<_>>();

    // Every subnet can receive gamma emission, priced by a fresh TAO/USD feed.
    GammaEnabled::<T>::put(true);
    TaoUsdPrice::<T>::put(TaoUsdPriceState {
        accepted: 400_000_000_000,
        feed: 400_000_000_000,
        fed_at: CURRENT_BLOCK,
    });

    Subtensor::<T>::init_new_network(NetUid::ROOT, TEMPO);
    Subtensor::<T>::set_network_registration_allowed(NetUid::ROOT, true);
    Subtensor::<T>::set_max_allowed_uids(NetUid::ROOT, MAINNET_NEURONS_PER_SUBNET);
    FirstEmissionBlockNumber::<T>::insert(NetUid::ROOT, CURRENT_BLOCK);
    LastEpochBlock::<T>::insert(NetUid::ROOT, CURRENT_BLOCK);
    LastMechansimStepBlock::<T>::insert(NetUid::ROOT, CURRENT_BLOCK);
    BlocksSinceLastStep::<T>::insert(NetUid::ROOT, 0);
    PendingEpochAt::<T>::insert(NetUid::ROOT, 0);
    SubtokenEnabled::<T>::insert(NetUid::ROOT, true);
    SubnetEmissionEnabled::<T>::insert(NetUid::ROOT, true);
    set_reserves::<T>(
        NetUid::ROOT,
        TaoBalance::from(SUBNET_TAO_RESERVE),
        AlphaBalance::from(SUBNET_ALPHA_RESERVE),
    );
    SubnetAlphaOut::<T>::insert(NetUid::ROOT, AlphaBalance::from(SUBNET_ALPHA_RESERVE));

    // Root is also populated because block_step ends by rebuilding root coldkey
    // staking maps. These root neurons mirror the high-cardinality account map
    // shape seen on a populated mainnet chain.
    let root_index = NetUidStorageIndex::from(NetUid::ROOT);
    initialize_block_step_neuron_vectors::<T>(NetUid::ROOT, MAINNET_NEURONS_PER_SUBNET);
    for uid in 0..MAINNET_NEURONS_PER_SUBNET {
        let hotkey: T::AccountId = account("block_step_root_hot", 0, u32::from(uid));
        let coldkey: T::AccountId = account("block_step_root_cold", 0, u32::from(uid));

        Owner::<T>::insert(&hotkey, &coldkey);
        Keys::<T>::insert(NetUid::ROOT, uid, &hotkey);
        Uids::<T>::insert(NetUid::ROOT, &hotkey, uid);
        BlockAtRegistration::<T>::insert(NetUid::ROOT, uid, 0);
        IsNetworkMember::<T>::insert(&hotkey, NetUid::ROOT, true);
        Subtensor::<T>::set_validator_permit_for_uid(NetUid::ROOT, uid, true);
        Subtensor::<T>::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &coldkey,
            NetUid::ROOT,
            AlphaBalance::from(VALIDATOR_ALPHA_STAKE),
        );

        if uid < MAINNET_VALIDATORS_PER_SUBNET {
            Weights::<T>::insert(root_index, uid, dense_weights.clone());
            Bonds::<T>::insert(root_index, uid, dense_weights.clone());
        }
    }

    // 128 live non-root subnets. Epoch-due subnets use the selected mode's size,
    // with 128 dense validator rows. Null does not read or write bonds. Only
    // the first `MaxEpochsPerBlock` subnets run their epoch in this block.
    for subnet_index in 1..=MAINNET_SUBNETS {
        let netuid = NetUid::from(subnet_index);
        let netuid_index = NetUidStorageIndex::from(netuid);
        let subnet_owner: T::AccountId =
            account("block_step_subnet_owner", u32::from(subnet_index), 0);
        let epoch_is_due_this_block = subnet_index <= max_epochs_this_block;
        let neuron_count = if null_epochs && epoch_is_due_this_block {
            crate::subnets::mechanism::NULL_UID_BUDGET
        } else {
            MAINNET_NEURONS_PER_SUBNET
        };
        let subnet_weights = dense_benchmark_weights(neuron_count);

        Subtensor::<T>::init_new_network(netuid, TEMPO);
        // Measure dynamic PoW price writes on every live subnet, including
        // disabled PoW admission, rather than a floor-only no-write fixture.
        Subtensor::<T>::set_min_difficulty(netuid, 1);
        Subtensor::<T>::set_max_difficulty(netuid, u64::MAX);
        Subtensor::<T>::set_difficulty(netuid, u64::MAX);

        if null_epochs && epoch_is_due_this_block {
            Subtensor::<T>::set_epoch_consensus(netuid, EpochConsensus::Null);
        }
        Subtensor::<T>::set_max_allowed_validators(netuid, MAINNET_VALIDATORS_PER_SUBNET);
        SubtokenEnabled::<T>::insert(netuid, true);
        SubnetEmissionEnabled::<T>::insert(netuid, true);
        // Exercise burn, recycle, owner payout and gamma shares together on every
        // emitting subnet. Production permits all of them to be nonzero, so the
        // block-step envelope must include their combined storage work.
        let burn = MAX_BURN_RECYCLE_EMISSION / 2;
        let recycle = MAX_BURN_RECYCLE_EMISSION.saturating_sub(burn);
        let owner = emission_fraction(1, 100);
        let miner = MIN_MINER_EMISSION;
        let gamma_share = emission_fraction(1, 100);
        let validator = EMISSION_WEIGHT_ONE
            .saturating_sub(MAX_BURN_RECYCLE_EMISSION)
            .saturating_sub(owner)
            .saturating_sub(miner)
            .saturating_sub(gamma_share.saturating_mul(u64::from(MAX_GAMMA_SHARES)));
        Subtensor::<T>::set_subnet_emission_weights_unchecked(
            netuid,
            [burn, recycle, owner, validator, miner],
        );
        // The most gamma shares a split has, to the subnets after this one.
        let mut shares = (1..=MAX_GAMMA_SHARES as u16)
            .map(|offset| {
                let target = subnet_index
                    .saturating_add(offset)
                    .saturating_sub(1)
                    .checked_rem(MAINNET_SUBNETS)
                    .unwrap_or_default()
                    .saturating_add(1);
                (NetUid::from(target), gamma_share)
            })
            .collect::<Vec<_>>();
        shares.sort();
        SubnetGammaEmission::<T>::insert(netuid, GammaEmission::truncate_from(shares));
        SubnetGammaEmissionWhitelisted::<T>::insert(netuid, true);
        SubnetGammaEnabled::<T>::insert(netuid, true);
        let owner_hotkey: T::AccountId =
            account("block_step_subnet_owner_hot", u32::from(subnet_index), 0);
        Owner::<T>::insert(&owner_hotkey, &subnet_owner);
        SubnetOwnerHotkey::<T>::insert(netuid, owner_hotkey);
        SubnetOwner::<T>::insert(netuid, subnet_owner);
        Subtensor::<T>::set_network_registration_allowed(netuid, true);
        Subtensor::<T>::set_max_allowed_uids(netuid, neuron_count);
        Subtensor::<T>::set_max_registrations_per_block(netuid, MAINNET_NEURONS_PER_SUBNET);
        Subtensor::<T>::set_target_registrations_per_interval(netuid, MAINNET_NEURONS_PER_SUBNET);
        Subtensor::<T>::set_burn(netuid, benchmark_registration_burn());
        set_reserves::<T>(
            netuid,
            TaoBalance::from(SUBNET_TAO_RESERVE),
            AlphaBalance::from(SUBNET_ALPHA_RESERVE),
        );
        SubnetAlphaOut::<T>::insert(netuid, AlphaBalance::from(SUBNET_ALPHA_RESERVE));
        FirstEmissionBlockNumber::<T>::insert(netuid, CURRENT_BLOCK);
        let spot = T::SwapInterface::current_alpha_price(netuid.into());
        SubnetFastMovingPrice::<T>::insert(netuid, spot);
        SubnetGammaPrice::<T>::insert(netuid, spot);

        if epoch_is_due_this_block {
            PendingEpochAt::<T>::insert(netuid, CURRENT_BLOCK);
            LastEpochBlock::<T>::insert(netuid, 0);
            LastMechansimStepBlock::<T>::insert(netuid, 0);
            BlocksSinceLastStep::<T>::insert(netuid, CURRENT_BLOCK);
            // Nonzero funded rewards exercise actual settlement, not just the
            // epoch calculation and zero-valued dividend housekeeping.
            PendingServerEmission::<T>::insert(netuid, AlphaBalance::from(1_000_000_000_000u64));
            PendingValidatorEmission::<T>::insert(netuid, AlphaBalance::from(1_000_000_000_000u64));
            // Every gamma share converts: one alpha each, its TAO in the subnet's account.
            PendingGammaEmission::<T>::insert(
                netuid,
                AlphaBalance::from(u64::from(MAX_GAMMA_SHARES).saturating_mul(1_000_000_000)),
            );
            if let Some(subnet_account) = Subtensor::<T>::get_subnet_account_id(netuid) {
                add_balance_to_coldkey_account::<T>(
                    &subnet_account,
                    TaoBalance::from(u64::from(MAX_GAMMA_SHARES).saturating_mul(10_000_000_000)),
                );
            }
        } else {
            PendingEpochAt::<T>::insert(netuid, 0);
            LastEpochBlock::<T>::insert(netuid, CURRENT_BLOCK);
            LastMechansimStepBlock::<T>::insert(netuid, CURRENT_BLOCK);
            BlocksSinceLastStep::<T>::insert(netuid, 0);
        }

        // Reset all vectors together: a production genesis may already have
        // registered neurons, whose vectors must not grow past this fixture's N.
        initialize_block_step_neuron_vectors::<T>(netuid, neuron_count);
        for uid in 0..neuron_count {
            let hotkey: T::AccountId =
                account("block_step_hot", u32::from(subnet_index), u32::from(uid));
            let coldkey: T::AccountId =
                account("block_step_cold", u32::from(subnet_index), u32::from(uid));

            Owner::<T>::insert(&hotkey, &coldkey);
            Keys::<T>::insert(netuid, uid, &hotkey);
            Uids::<T>::insert(netuid, &hotkey, uid);
            BlockAtRegistration::<T>::insert(netuid, uid, 0);
            IsNetworkMember::<T>::insert(&hotkey, netuid, true);
            Subtensor::<T>::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &coldkey,
                netuid,
                AlphaBalance::from(VALIDATOR_ALPHA_STAKE),
            );

            if null_epochs && epoch_is_due_this_block && expensive_pools {
                // The weight envelope must cover the general deposit fallback,
                // not assume every miner qualifies for a sole-owner fast path.
                let nominator: T::AccountId = account(
                    "block_step_nominator",
                    u32::from(subnet_index),
                    u32::from(uid),
                );
                Subtensor::<T>::increase_stake_for_hotkey_and_coldkey_on_subnet(
                    &hotkey,
                    &nominator,
                    netuid,
                    AlphaBalance::from(VALIDATOR_ALPHA_STAKE),
                );
            }

            // Worst case for coinbase: every incentivized miner has standing
            // collateral that must be settled. Alternate below-floor capture
            // (stake write into the lock) and above-floor drain (release back
            // to free stake) so both settle branches are measured. Only seed
            // epoch-due subnets so ambient live state stays cheap.
            if epoch_is_due_this_block && (!null_epochs || expensive_pools) {
                let (locked, min_locked) = if uid % 2 == 0 {
                    (
                        AlphaBalance::from(VALIDATOR_ALPHA_STAKE / 4),
                        AlphaBalance::from(VALIDATOR_ALPHA_STAKE),
                    )
                } else {
                    (
                        AlphaBalance::from(VALIDATOR_ALPHA_STAKE),
                        AlphaBalance::from(VALIDATOR_ALPHA_STAKE / 4),
                    )
                };
                MinerCollateral::<T>::insert(
                    (netuid, &hotkey, &coldkey),
                    MinerCollateralState {
                        locked,
                        drain_ratio: U64F64::saturating_from_num(1),
                        min_locked,
                        earned: AlphaBalance::ZERO,
                    },
                );
                ColdkeyMinerCollateral::<T>::insert(netuid, &coldkey, locked);
                ColdkeyCollateralHotkeys::<T>::mutate(netuid, &coldkey, |hotkeys| {
                    if !hotkeys.contains(&hotkey) {
                        let _ = hotkeys.try_push(hotkey.clone());
                    }
                });
            }

            if uid < MAINNET_VALIDATORS_PER_SUBNET {
                Subtensor::<T>::set_validator_permit_for_uid(
                    netuid,
                    uid,
                    !null_epochs || !epoch_is_due_this_block || uid == 0,
                );
                Weights::<T>::insert(netuid_index, uid, subnet_weights.clone());
                if !null_epochs || !epoch_is_due_this_block {
                    Bonds::<T>::insert(netuid_index, uid, subnet_weights.clone());
                }
            }
            if null_epochs && epoch_is_due_this_block && uid >= MAINNET_VALIDATORS_PER_SUBNET {
                // Historical dense rows survive permit churn, but Null epochs
                // must load only the elected validator's row.
                Weights::<T>::insert(netuid_index, uid, subnet_weights.clone());
            }
        }
    }
}

/// A heavy state for one Null epoch over `mechanisms` and `uid_count`.
///
/// Every UID holds a distinct positive stake and belongs to registered
/// five-child and five-parent rings, so each one earns a dividend. The emission
/// split gives every mechanism its own budgets. The elected validator holds, in
/// every mechanism, the longest row that mechanism index ever admitted. Commit
/// reveal is enabled, with the Null commit queue filled for the current epoch.
/// Returns the subnet and the miner, local dividend and root budgets to settle.
///
/// The stake graph is not at its limit. A UID can hold `MAX_PARENTS_PER_CHILD`
/// parents, and a list stored before that limit can be longer. Each parent that
/// is not registered on the subnet costs two stake reads. The measured weight
/// does not cover that work.
pub(super) fn setup_null_epoch_benchmark<T: Config>(
    mechanisms: u32,
    uid_count: u32,
) -> (NetUid, AlphaBalance, AlphaBalance, AlphaBalance) {
    const TEMPO: u16 = 360;
    const CURRENT_BLOCK: u64 = 7_000;
    const RING: u16 = 5;

    let netuid = NetUid::from(1);
    let mechanisms = mechanisms.clamp(1, u32::from(MAX_MECHANISM_COUNT_PER_SUBNET)) as u8;
    let n = uid_count.clamp(1, u32::from(NULL_UID_BUDGET)) as u16;

    set_benchmark_block_number::<T>(CURRENT_BLOCK);
    StakeThreshold::<T>::put(0u64);
    Subtensor::<T>::set_tao_weight(u64::MAX / 6);
    Subtensor::<T>::init_new_network(netuid, TEMPO);
    Subtensor::<T>::set_epoch_consensus(netuid, EpochConsensus::Null);
    Subtensor::<T>::set_max_allowed_uids(netuid, NULL_UID_BUDGET);
    Subtensor::<T>::set_max_allowed_validators(netuid, 1);
    VotingPowerTrackingEnabled::<T>::insert(netuid, true);
    MaxMechanismCount::<T>::put(MechId::from(MAX_MECHANISM_COUNT_PER_SUBNET));
    MechanismCountCurrent::<T>::insert(netuid, MechId::from(mechanisms));

    // Shares 1 : 2 : ... : m, so no two mechanisms split to the same budget.
    let weight_sum = u32::from(mechanisms) * (u32::from(mechanisms) + 1) / 2;
    let mut split = (1..=u32::from(mechanisms))
        .map(|weight| (u32::from(u16::MAX) * weight / weight_sum) as u16)
        .collect::<Vec<_>>();
    let assigned = split.iter().map(|share| u32::from(*share)).sum::<u32>();
    if let Some(last) = split.last_mut() {
        *last += (u32::from(u16::MAX) - assigned) as u16;
    }
    MechanismEmissionSplit::<T>::insert(netuid, split);

    // A benchmark genesis may already hold neurons on this subnet.
    let _ = Keys::<T>::clear_prefix(netuid, u32::MAX, None);
    initialize_block_step_neuron_vectors::<T>(netuid, n);
    let hotkeys = (0..n)
        .map(|uid| account::<T::AccountId>("null_epoch_hot", u32::from(uid), 0))
        .collect::<Vec<_>>();
    let links = RING.min(n - 1);
    let ring = |uid: u16, offset: u16| -> T::AccountId {
        hotkeys
            .get(usize::from((uid + offset) % n))
            .cloned()
            .unwrap()
    };
    for (uid, hotkey) in (0..n).zip(&hotkeys) {
        let coldkey: T::AccountId = account("null_epoch_cold", u32::from(uid), 0);
        Owner::<T>::insert(hotkey, coldkey);
        Keys::<T>::insert(netuid, uid, hotkey);
        Uids::<T>::insert(netuid, hotkey, uid);
        BlockAtRegistration::<T>::insert(netuid, uid, 0);
        IsNetworkMember::<T>::insert(hotkey, netuid, true);
        TotalHotkeyAlpha::<T>::insert(
            hotkey,
            netuid,
            AlphaBalance::from(1_000_000_000 + 1_000_003 * u64::from(uid)),
        );
        TotalHotkeyAlpha::<T>::insert(
            hotkey,
            NetUid::ROOT,
            AlphaBalance::from(500_000_000 + 700_001 * u64::from(uid)),
        );
        ChildKeys::<T>::insert(
            hotkey,
            netuid,
            (1..=links)
                .map(|offset| (u64::MAX / 10, ring(uid, offset)))
                .collect::<Vec<_>>(),
        );
        ParentKeys::<T>::insert(
            hotkey,
            netuid,
            (1..=links)
                .map(|offset| (u64::MAX / 10, ring(uid, n - offset)))
                .collect::<Vec<_>>(),
        );
    }

    let (stakes, _, _) = Subtensor::<T>::get_stake_weights_for_network(netuid);
    let winner = Subtensor::<T>::null_validator_winner(&stakes).unwrap() as u16;
    let winner_hotkey = ring(winner, 0);
    ValidatorPermit::<T>::insert(netuid, (0..n).map(|uid| uid == winner).collect::<Vec<_>>());
    // The owner is registered and is not the validator: its self-weight stays masked.
    SubnetOwnerHotkey::<T>::insert(netuid, ring(winner, 1));

    Subtensor::<T>::set_commit_reveal_weights_enabled(netuid, true);
    let epoch = Subtensor::<T>::current_epoch_with_lookahead(netuid);
    let queued = (NULL_COMMIT_QUEUE_COUNT / usize::from(mechanisms)).max(1);
    let payload: BoundedVec<u8, ConstU32<MAX_CRV3_COMMIT_SIZE_BYTES>> =
        vec![0u8; NULL_COMMIT_QUEUE_BYTES / NULL_COMMIT_QUEUE_COUNT]
            .try_into()
            .unwrap();
    for mechanism in 0..mechanisms {
        let index = Subtensor::<T>::get_mechanism_storage_index(netuid, MechId::from(mechanism));
        // Every UID is active, and the validator's row is newer than each registration.
        LastUpdate::<T>::insert(index, vec![CURRENT_BLOCK - 1; usize::from(n)]);
        Incentive::<T>::insert(index, vec![PerU16::zero(); usize::from(n)]);
        ConsensusByMechanism::<T>::insert(index, vec![PerU16::zero(); usize::from(n)]);

        // Mechanism `k` only ever admitted `TOTAL_NULL_WEIGHT_BUDGET / (k + 1)` entries.
        let row_len = n.min(TOTAL_NULL_WEIGHT_BUDGET / (u16::from(mechanism) + 1));
        let mut row = (0..row_len)
            .map(|target| {
                (
                    target,
                    1 + (target.wrapping_mul(7919) ^ u16::from(mechanism)) % 1000,
                )
            })
            .collect::<Vec<_>>();
        // Stored rows keep submission order: shuffle with a fixed-seed Fisher-Yates.
        let mut state = 0x9E37_79B9_u32 ^ u32::from(mechanism);
        for last in (1..row.len()).rev() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            row.swap(last, state as usize % (last + 1));
        }
        Weights::<T>::insert(index, winner, row);

        WeightCommits::<T>::insert(
            index,
            &winner_hotkey,
            VecDeque::from([(H256::zero(), epoch, CURRENT_BLOCK - 1, 0)]),
        );
        TimelockedWeightCommits::<T>::insert(
            index,
            epoch,
            (0..queued)
                .map(|slot| {
                    (
                        ring(winner, slot as u16),
                        CURRENT_BLOCK - 1,
                        payload.clone(),
                        slot as u64,
                    )
                })
                .collect::<VecDeque<_>>(),
        );
    }

    (
        netuid,
        AlphaBalance::from(1_000_000_000_000_u64),
        AlphaBalance::from(700_000_000_000_u64),
        AlphaBalance::from(300_000_000_000_u64),
    )
}

pub(super) fn runtime_call<T: Config>(call: Call<T>) -> <T as frame_system::Config>::RuntimeCall {
    <T as Config>::RuntimeCall::from(call).into()
}

pub(super) fn setup_extension_neuron<T: Config>(netuid: NetUid, hotkey: &T::AccountId) {
    Subtensor::<T>::init_new_network(netuid, 0);
    Subtensor::<T>::set_max_allowed_uids(netuid, GLOBAL_MAX_SUBNET_COUNT);
    Subtensor::<T>::append_neuron(netuid, hotkey, 0);
}

pub(super) fn benchmark_evm_secret_key() -> libsecp256k1::SecretKey {
    let seed = [42u8; 32];

    match libsecp256k1::SecretKey::parse(&seed) {
        Ok(secret_key) => secret_key,
        Err(_) => panic!("benchmark EVM secret key must be valid"),
    }
}

pub(super) fn evm_key_from_secret_key(secret_key: &libsecp256k1::SecretKey) -> H160 {
    let public_key = libsecp256k1::PublicKey::from_secret_key(secret_key);
    let uncompressed = public_key.serialize();

    let public_key_without_prefix = match uncompressed.get(1..) {
        Some(public_key_without_prefix) => public_key_without_prefix,
        None => panic!("uncompressed secp256k1 public key must contain a prefix byte"),
    };

    let hashed_public_key = sp_io::hashing::keccak_256(public_key_without_prefix);

    let evm_key_bytes = match hashed_public_key.get(12..) {
        Some(evm_key_bytes) => evm_key_bytes,
        None => panic!("keccak256 hash must be 32 bytes"),
    };

    H160::from_slice(evm_key_bytes)
}

pub(super) fn signature_for_associate_evm_key<T: Config>(
    hotkey: &T::AccountId,
    block_number: u64,
    secret_key: &libsecp256k1::SecretKey,
) -> ecdsa::Signature {
    let block_hash = sp_io::hashing::keccak_256(block_number.encode().as_ref());

    let mut message = hotkey.encode();
    message.extend_from_slice(&block_hash);

    let message_hash = Subtensor::<T>::hash_message_eip191(message);
    let secp_message = libsecp256k1::Message::parse(&message_hash);

    let (secp_signature, recovery_id) = libsecp256k1::sign(&secp_message, secret_key);

    let mut signature = [0u8; 65];
    let serialized_signature = secp_signature.serialize();

    let signature_bytes = match signature.get_mut(..64) {
        Some(signature_bytes) => signature_bytes,
        None => panic!("benchmark ECDSA signature buffer must contain 64 signature bytes"),
    };
    signature_bytes.copy_from_slice(&serialized_signature);

    let recovery_id_byte = match signature.get_mut(64) {
        Some(recovery_id_byte) => recovery_id_byte,
        None => panic!("benchmark ECDSA signature buffer must contain a recovery id byte"),
    };
    *recovery_id_byte = recovery_id.serialize();

    ecdsa::Signature::from_raw(signature)
}

pub(super) fn setup_worst_case_registered_subnet<T: Config>(
    label: &'static str,
    netuid: NetUid,
    uid_count: u32,
) -> (T::AccountId, T::AccountId, Vec<u16>, Vec<u16>) {
    let uid_count = uid_count.clamp(1, 4096);
    let mut uids = Vec::with_capacity(uid_count as usize);
    let mut weights = Vec::with_capacity(uid_count as usize);
    let mut signer_hotkey: Option<T::AccountId> = None;
    let mut signer_coldkey: Option<T::AccountId> = None;

    Subtensor::<T>::init_new_network(netuid, 1);
    SubtokenEnabled::<T>::insert(netuid, true);
    Subtensor::<T>::set_network_registration_allowed(netuid, true);
    Subtensor::<T>::set_max_allowed_uids(netuid, 4096);
    Subtensor::<T>::set_max_registrations_per_block(netuid, 4096);
    Subtensor::<T>::set_target_registrations_per_interval(netuid, 4096);
    Subtensor::<T>::set_difficulty(netuid, 1);
    Subtensor::<T>::set_weights_set_rate_limit(netuid, 0);
    Subtensor::<T>::set_stake_threshold(0);
    set_reserves::<T>(
        netuid,
        TaoBalance::from(1_000_000_000_000_u64),
        AlphaBalance::from(1_000_000_000_000_000_u64),
    );

    for seed in 0..uid_count {
        let hotkey: T::AccountId = account(label, seed, 1);
        let coldkey: T::AccountId = account(label, seed, 2);
        Burn::<T>::insert(netuid, benchmark_registration_burn());
        RegistrationsThisInterval::<T>::insert(netuid, 0);
        fund_for_registration::<T>(netuid, &coldkey);

        assert_ok!(Subtensor::<T>::burned_register(
            RawOrigin::Signed(coldkey.clone()).into(),
            netuid,
            hotkey.clone(),
        ));

        let uid = Subtensor::<T>::get_uid_for_net_and_hotkey(netuid, &hotkey).unwrap();
        Subtensor::<T>::set_validator_permit_for_uid(netuid, uid, true);
        uids.push(uid);
        weights.push(uid.saturating_add(1));

        if signer_hotkey.is_none() {
            signer_hotkey = Some(hotkey);
            signer_coldkey = Some(coldkey);
        }
    }

    (
        signer_hotkey.unwrap(),
        signer_coldkey.unwrap(),
        uids,
        weights,
    )
}

pub(super) fn setup_mechanism_weight_benchmark<T: Config>(
    _mecid: subtensor_runtime_common::MechId,
    uid_count: u32,
) -> (NetUid, T::AccountId, Vec<u16>, Vec<u16>, Vec<u16>, u64) {
    let netuid = NetUid::from(1);
    let version_key: u64 = 0;
    let (hotkey, _coldkey, uids, weight_values) =
        setup_worst_case_registered_subnet::<T>("mechanism", netuid, uid_count);
    let salt: Vec<u16> = vec![u16::MAX; uid_count.clamp(1, 4096) as usize];
    Subtensor::<T>::set_commit_reveal_weights_enabled(netuid, true);

    (netuid, hotkey, uids, weight_values, salt, version_key)
}

/// Price a sparse row against full-size UID-indexed storage, even when `n` is
/// small. Growing these vectors by registration would make setup quadratic.
pub(super) fn setup_null_weight_benchmark<T: Config>(
    n: u32,
) -> (NetUid, T::AccountId, Vec<u16>, Vec<u16>, Vec<u16>) {
    let netuid = NetUid::from(1);
    let size = crate::subnets::mechanism::NULL_UID_BUDGET;
    let index = NetUidStorageIndex::from(netuid);
    Subtensor::<T>::init_new_network(netuid, 0);
    Subtensor::<T>::set_epoch_consensus(netuid, EpochConsensus::Null);
    Subtensor::<T>::set_max_allowed_uids(netuid, size);
    Subtensor::<T>::set_weights_set_rate_limit(netuid, 0);
    Subtensor::<T>::set_stake_threshold(0);
    Subtensor::<T>::set_min_allowed_weights(netuid, 0);
    SubtokenEnabled::<T>::insert(netuid, true);
    SubnetworkN::<T>::insert(netuid, size);
    LastUpdate::<T>::insert(index, vec![0u64; usize::from(size)]);
    ValidatorPermit::<T>::insert(netuid, (0..size).map(|uid| uid == 0).collect::<Vec<_>>());
    let signer: T::AccountId = account("null_weight_hot", 0, 0);
    for uid in 0..size {
        let hotkey: T::AccountId = account("null_weight_hot", u32::from(uid), 0);
        Keys::<T>::insert(netuid, uid, &hotkey);
        Uids::<T>::insert(netuid, &hotkey, uid);
    }
    Owner::<T>::insert(&signer, &signer);
    Subtensor::<T>::increase_stake_for_hotkey_and_coldkey_on_subnet(
        &signer,
        &signer,
        netuid,
        1_000_000_000u64.into(),
    );
    let row_size = n.clamp(1, u32::from(size)) as u16;
    let uids = (0..row_size).collect::<Vec<_>>();
    let values = (1..=row_size).collect::<Vec<_>>();
    let salt = vec![u16::MAX; usize::from(row_size)];
    (netuid, signer, uids, values, salt)
}

/// Fill Null admission to both quotas with distinct eligible validators so a
/// leading full-row submission measures stake comparisons and eviction writes.
pub(super) fn setup_null_commit_queue<T: Config>(netuid: NetUid, winner: &T::AccountId) {
    use scale_info::prelude::collections::VecDeque;
    // FRAME can advance block zero to one before the measured dispatch. Keep
    // this fixture in a stable epoch so the full queue is actually read.
    Subtensor::<T>::set_tempo_unchecked(netuid, 0);
    set_benchmark_block_number::<T>(10);
    Subtensor::<T>::set_epoch_consensus(netuid, EpochConsensus::Null);
    MechanismCountCurrent::<T>::insert(netuid, subtensor_runtime_common::MechId::from(1));
    Subtensor::<T>::set_max_allowed_uids(netuid, crate::subnets::mechanism::NULL_UID_BUDGET);
    Subtensor::<T>::set_stake_threshold(0);
    Subtensor::<T>::increase_stake_for_hotkey_and_coldkey_on_subnet(
        winner,
        winner,
        netuid,
        1_000_000_000u64.into(),
    );
    let epoch = Subtensor::<T>::current_epoch_with_lookahead(netuid);
    let mut queue = VecDeque::new();
    for seed in 0..NULL_COMMIT_QUEUE_COUNT {
        let hotkey: T::AccountId = account("null_queued", seed as u32, 0);
        let uid = Subtensor::<T>::get_subnetwork_n(netuid);
        Subtensor::<T>::append_neuron(netuid, &hotkey, 0);
        Subtensor::<T>::set_validator_permit_for_uid(netuid, uid, true);
        Subtensor::<T>::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &hotkey,
            netuid,
            1u64.into(),
        );
        let payload: BoundedVec<u8, ConstU32<MAX_CRV3_COMMIT_SIZE_BYTES>> =
            vec![0u8; NULL_COMMIT_QUEUE_BYTES / NULL_COMMIT_QUEUE_COUNT]
                .try_into()
                .unwrap();
        queue.push_back((hotkey, 0, payload, seed as u64));
    }
    let size = usize::from(crate::subnets::mechanism::NULL_UID_BUDGET);
    SubnetworkN::<T>::insert(netuid, size as u16);
    ValidatorPermit::<T>::mutate(netuid, |permits| permits.resize(size, false));
    LastUpdate::<T>::mutate(NetUidStorageIndex::from(netuid), |updates| {
        updates.resize(size, 0)
    });
    TimelockedWeightCommits::<T>::insert(NetUidStorageIndex::from(netuid), epoch, queue);
}

/// A subnet whose index hotkey has its turn in the idle step in this block, in the state
/// that costs the step the most. Returns the subnet and the children that the rule keeps
/// there, sorted.
///
/// The subnet has every UID that the type of a UID allows, which is far more than the
/// chain lets a subnet have. Each holds a permit and earned a dividend: the rule orders
/// them all. The first [`MAX_INDEX_CANDIDATES`] earned the most, and each takes no
/// more than the rule accepts, so the rule reads the list of parents of every one. All
/// but the last [`MAX_INDEX_CHILDREN`] of them have a list from before the limit, of the
/// most entries that the index reads ([`MAX_LEGACY_PARENTS`]): no room. The last ones
/// have a list one short of full: the longest that still has room for the index. The
/// index has as many other children now, each with a full list of parents, and every one
/// of those lists is rewritten. The list of index subnets is at its longest. The index
/// is due a refresh if `due`. If not, the step only looks.
pub(super) fn setup_index_refresh_benchmark<T: Config>(due: bool) -> (NetUid, Vec<T::AccountId>) {
    // The step takes its turn from the block number. A benchmark on the runtime starts at
    // block zero, and the block number is set to one after this setup: fix it here.
    set_benchmark_block_number::<T>(7_000);
    let netuid = NetUid::from(1);
    Subtensor::<T>::init_new_network(netuid, 1);
    let index = Subtensor::<T>::index_hotkey(netuid);
    let now = Subtensor::<T>::get_current_block_as_u64();

    // The vectors of the epoch are not bounded in storage. The count of a subnet's UIDs is
    // a `u16`, so no vector has more entries than this.
    let uids = u16::MAX;
    ValidatorPermit::<T>::insert(netuid, vec![true; usize::from(uids)]);
    Dividends::<T>::insert(
        netuid,
        (0..uids)
            .map(|uid| PerU16::from_parts(u16::MAX - uid))
            .collect::<Vec<_>>(),
    );

    // The rule accepts a child whose take is at most the highest delegate take.
    MaxDelegateTake::<T>::put(PerU16::from_percent(18));
    MinChildkeyTake::<T>::put(PerU16::zero());

    let parents = |child: u32, entries: usize| {
        (0..entries as u32)
            .map(|parent| (1u64, account::<T::AccountId>("index_parent", parent, child)))
            .collect::<Vec<_>>()
    };
    // One short of full: the child has room for the index.
    let room_for_one = MAX_PARENTS_PER_CHILD - 1;
    LongestParentKeys::<T>::put(MAX_LEGACY_PARENTS as u32);
    let candidates = MAX_INDEX_CANDIDATES as u16;
    let passed_over = candidates - MAX_INDEX_CHILDREN as u16;
    let mut kept = Vec::new();
    for uid in 0..candidates {
        let hotkey: T::AccountId = account("index_candidate", u32::from(uid), 0);
        Keys::<T>::insert(netuid, uid, &hotkey);
        if uid < passed_over {
            ParentKeys::<T>::insert(&hotkey, netuid, parents(u32::from(uid), MAX_LEGACY_PARENTS));
        } else {
            ParentKeys::<T>::insert(&hotkey, netuid, parents(u32::from(uid), room_for_one));
            kept.push(hotkey);
        }
    }
    kept.sort();

    let proportion = u64::MAX / MAX_INDEX_CHILDREN as u64;
    let children = (0..MAX_INDEX_CHILDREN as u32)
        .map(|child| {
            let hotkey: T::AccountId = account("index_child", child, 0);
            let mut parents = parents(u32::from(candidates) + child, room_for_one);
            parents.push((proportion, index.clone()));
            ParentKeys::<T>::insert(&hotkey, netuid, parents);
            (proportion, hotkey)
        })
        .collect::<Vec<_>>();
    ChildKeys::<T>::insert(&index, netuid, children);

    // Every place in the list is taken, and this subnet holds the place of this block.
    let turn = now % u64::from(MAX_INDEX_SUBNETS);
    let subnets = (0..u64::from(MAX_INDEX_SUBNETS))
        .map(|place| {
            if place == turn {
                netuid
            } else {
                NetUid::from(2 + place as u16)
            }
        })
        .collect::<Vec<_>>();
    IndexSubnets::<T>::put(BoundedVec::truncate_from(subnets));
    IndexRefreshedAt::<T>::insert(netuid, now);
    PendingChildKeyCooldown::<T>::put(u64::from(!due));
    (netuid, kept)
}
