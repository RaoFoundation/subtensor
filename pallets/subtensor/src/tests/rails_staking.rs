#![allow(clippy::arithmetic_side_effects, clippy::unwrap_used)]

use codec::Decode;
use frame_support::{assert_err, assert_noop, assert_ok, weights::Weight};
use sp_core::{H160, U256};
use sp_runtime::traits::{AccountIdConversion, Hash};
use substrate_fixed::types::I96F32;
use subtensor_runtime_common::{
    AlphaBalance, NetUid, TaoBalance, Token,
    rails::{
        ALPHA_VAULT_ACCOUNT, BASKET_ACCOUNT_TAG, BASKET_MAX_STAKING_HOTKEYS, BridgedPayment,
        HUB_PALLET_ID, LIQUIDITY_BOOK_PALLET_ID, OriginChain, Payer, RailsStaking, SubnetStatus,
        TAO_HOTKEY_ACCOUNT, TAO_VAULT_ACCOUNT, is_pool_account,
    },
};

use super::claim_root::{flush_baskets, fund_pool, register_on_root, zero_claim_threshold};
use super::gamma::{OWNER_COLDKEY, OWNER_HOTKEY, TAO, gamma_subnet};
use super::mock::*;
use crate::weights::WeightInfo;
use crate::*;

/// The hub's keyless account that stakes for a subnet.
const VAULT: u64 = 9_000;
/// The service that `gamma_subnet` lists.
const SERVICE: u64 = 7_000;

/// The hub's view of staking.
type Staking = SubtensorModule;

fn vault() -> U256 {
    U256::from(VAULT)
}

fn fund_vault(tao: u64) {
    add_balance_to_coldkey_account(&vault(), TaoBalance::from(tao));
}

fn vault_balance() -> u64 {
    SubtensorModule::get_coldkey_balance(&vault()).into()
}

fn existential_deposit() -> u64 {
    ExistentialDeposit::get().into()
}

/// A subnet with a deep pool, and its index hotkey open for the vault.
fn subnet_with_index() -> NetUid {
    let netuid = add_dynamic_network(&U256::from(OWNER_HOTKEY), &U256::from(OWNER_COLDKEY));
    setup_reserves(netuid, (1_000_000 * TAO).into(), (1_000_000 * TAO).into());
    // As the genesis of a new chain leaves it: no list of parents, and that is measured.
    LongestParentKeys::<Test>::put(0);
    assert_ok!(<Staking as RailsStaking<U256>>::open_index(
        netuid,
        &vault()
    ));
    netuid
}

fn staked(netuid: NetUid) -> u64 {
    <Staking as RailsStaking<U256>>::staked(&vault(), netuid).into()
}

/// Runs the cleanup of dissolved subnets to its end.
fn finish_dissolution() {
    for _ in 0..64 {
        if DissolveCleanupQueue::<Test>::get().is_empty() {
            return;
        }
        SubtensorModule::on_idle(0, Weight::from_parts(u64::MAX, u64::MAX));
    }
    panic!("dissolution did not finish");
}

#[test]
fn the_hub_reads_a_subnets_age_and_pool() {
    new_test_ext(1).execute_with(|| {
        System::set_block_number(42);
        let netuid = add_dynamic_network(&U256::from(OWNER_HOTKEY), &U256::from(OWNER_COLDKEY));
        assert_eq!(Staking::subnet_registered_at(netuid), 42);
        SubnetTAO::<Test>::insert(netuid, TaoBalance::from(5_000u64));
        SubnetAlphaIn::<Test>::insert(netuid, AlphaBalance::from(9_000u64));
        assert_eq!(
            Staking::pool_reserves(netuid),
            (TaoBalance::from(5_000u64), AlphaBalance::from(9_000u64))
        );
        // Every netuid of a subnet is below the bound.
        assert!(u16::from(netuid) < <Staking as RailsStaking<U256>>::netuid_bound());
        assert!(SubnetLimit::<Test>::get() < <Staking as RailsStaking<U256>>::netuid_bound());
    });
}

#[test]
fn subnet_status_follows_the_life_of_a_netuid() {
    new_test_ext(1).execute_with(|| {
        let status = <Staking as RailsStaking<U256>>::subnet_status;
        assert_eq!(status(NetUid::ROOT), SubnetStatus::Absent);
        assert_eq!(status(NetUid::from(77)), SubnetStatus::Absent);

        let netuid = add_dynamic_network(&U256::from(OWNER_HOTKEY), &U256::from(OWNER_COLDKEY));
        let SubnetStatus::Live { generation } = status(netuid) else {
            panic!("the subnet does not live");
        };

        // While the stake of a dissolved subnet is paid out, the netuid is neither.
        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        assert_eq!(status(netuid), SubnetStatus::Dissolving);
        finish_dissolution();
        assert_eq!(status(netuid), SubnetStatus::Absent);

        // Another subnet at the same netuid is another generation.
        let again = add_dynamic_network(&U256::from(OWNER_HOTKEY), &U256::from(OWNER_COLDKEY));
        assert_eq!(again, netuid);
        assert_eq!(
            status(netuid),
            SubnetStatus::Live {
                generation: generation + 1
            }
        );
    });
}

#[test]
fn subnet_name_is_the_published_identity() {
    new_test_ext(1).execute_with(|| {
        let netuid = NetUid::from(1);
        assert_eq!(<Staking as RailsStaking<U256>>::subnet_name(netuid), None);
        SubnetIdentitiesV3::<Test>::insert(
            netuid,
            SubnetIdentityOfV3 {
                subnet_name: b"Chutes".to_vec(),
                ..Default::default()
            },
        );
        assert_eq!(
            <Staking as RailsStaking<U256>>::subnet_name(netuid),
            Some(b"Chutes".to_vec())
        );
    });
}

#[test]
fn a_vault_stakes_at_the_index_hotkey_and_is_told_what_it_got() {
    new_test_ext(1).execute_with(|| {
        let netuid = subnet_with_index();
        let index = SubtensorModule::index_hotkey(netuid);
        assert_eq!(Owner::<Test>::get(index), vault());

        // The first stake leaves the existential deposit in the vault.
        fund_vault(100 * TAO);
        let first =
            <Staking as RailsStaking<U256>>::stake(&vault(), netuid, (100 * TAO).into()).unwrap();
        assert!(u64::from(first) > 99 * TAO);
        assert_eq!(staked(netuid), u64::from(first));
        assert_eq!(vault_balance(), existential_deposit());

        // Later stakes use all they are given. The answer is the growth of the position.
        fund_vault(50 * TAO);
        let second =
            <Staking as RailsStaking<U256>>::stake(&vault(), netuid, (50 * TAO).into()).unwrap();
        assert_eq!(staked(netuid), u64::from(first) + u64::from(second));
        assert_eq!(vault_balance(), existential_deposit());
        assert_eq!(
            SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(&index, &vault(), netuid),
            (u64::from(first) + u64::from(second)).into()
        );
    });
}

#[test]
fn a_vault_unstakes_exactly_what_it_asks_for() {
    new_test_ext(1).execute_with(|| {
        let netuid = subnet_with_index();
        fund_vault(100 * TAO);
        <Staking as RailsStaking<U256>>::stake(&vault(), netuid, (100 * TAO).into()).unwrap();
        let held = staked(netuid);
        let balance = vault_balance();

        let tao =
            <Staking as RailsStaking<U256>>::unstake(&vault(), netuid, (held / 4).into()).unwrap();

        // The answer is the TAO that reached the vault's balance.
        assert_eq!(vault_balance(), balance + u64::from(tao));
        assert!(u64::from(tao) > 24 * TAO && u64::from(tao) < 25 * TAO);
        assert!(staked(netuid).abs_diff(held - held / 4) <= 1);

        // The extrinsic lowers a request to what is staked. The hub is refused instead: it
        // must not hand out shares' worth of TAO that it did not get.
        let held = staked(netuid);
        assert_noop!(
            <Staking as RailsStaking<U256>>::unstake(&vault(), netuid, (held + 1).into()),
            Error::<Test>::NotEnoughStakeToWithdraw
        );
        // It can take everything out.
        assert_ok!(<Staking as RailsStaking<U256>>::unstake(
            &vault(),
            netuid,
            held.into()
        ));
        assert_eq!(staked(netuid), 0);
    });
}

#[test]
fn staking_needs_an_open_index() {
    new_test_ext(1).execute_with(|| {
        let netuid = add_dynamic_network(&U256::from(OWNER_HOTKEY), &U256::from(OWNER_COLDKEY));
        setup_reserves(netuid, (1_000_000 * TAO).into(), (1_000_000 * TAO).into());
        fund_vault(100 * TAO);
        assert_noop!(
            <Staking as RailsStaking<U256>>::stake(&vault(), netuid, (100 * TAO).into()),
            Error::<Test>::HotKeyAccountNotExists
        );
        // Root has no index.
        assert_noop!(
            <Staking as RailsStaking<U256>>::open_index(NetUid::ROOT, &vault()),
            Error::<Test>::SubnetNotExists
        );
    });
}

#[test]
fn a_dissolved_subnet_pays_the_vaults_stake_to_the_vault_in_tao() {
    new_test_ext(1).execute_with(|| {
        let netuid = subnet_with_index();
        fund_vault(100 * TAO);
        <Staking as RailsStaking<U256>>::stake(&vault(), netuid, (100 * TAO).into()).unwrap();
        assert!(IndexSubnets::<Test>::get().contains(&netuid));
        let balance = vault_balance();

        assert_ok!(SubtensorModule::do_dissolve_network(netuid));
        // The index closes with the subnet.
        assert!(!IndexSubnets::<Test>::get().contains(&netuid));
        assert!(!IndexRefreshedAt::<Test>::contains_key(netuid));
        finish_dissolution();

        // The stake is gone and its worth is in the vault account, where the hub's wind-down
        // divides it among the shares.
        assert_eq!(staked(netuid), 0);
        assert!(vault_balance() > balance + TAO, "{}", vault_balance());
    });
}

#[test]
fn a_spend_for_a_bridged_payer_goes_through_the_credits_path() {
    new_test_ext(1).execute_with(|| {
        let netuid = gamma_subnet();
        let payer = Payer::Evm {
            chain_id: 8453,
            address: H160::repeat_byte(0xAB),
        };
        fund_vault(5 * TAO);

        let (alpha, gamma) = <Staking as RailsStaking<U256>>::spend_at_service(
            &vault(),
            netuid,
            &U256::from(SERVICE),
            (5 * TAO).into(),
            u64::MAX,
            BridgedPayment {
                payer: payer.clone(),
                origin_chain: OriginChain::Evm(8453),
                origin_nonce: 3,
            },
        )
        .unwrap();

        assert!(u64::from(alpha) > 4 * TAO);
        assert_eq!(
            GammaSpentByPayer::<Test>::get((netuid, U256::from(SERVICE), payer)),
            gamma
        );
        // The account that pays keeps its existential deposit, and nothing else.
        assert_eq!(vault_balance(), existential_deposit());
    });
}

#[test]
fn the_weight_of_opening_an_index_covers_a_refresh() {
    new_test_ext(1).execute_with(|| {
        let weight = <Staking as RailsStaking<U256>>::open_index_weight();
        let refresh = SubtensorModule::index_refresh_weight();
        assert!(refresh.proof_size() > 0);
        assert!(weight.all_gte(refresh));
        assert!(weight.ref_time() > refresh.ref_time());
    });
}

// ---------------------------------------------------------------- root

/// The root network, and `hotkey` as one of its validators.
fn root_validator(hotkey: u64, uid: u16) -> U256 {
    if !SubtensorModule::if_subnet_exist(NetUid::ROOT) {
        add_network(NetUid::ROOT, 10, 0);
        // A stake on root takes root alpha one for one.
        SubnetAlphaIn::<Test>::insert(NetUid::ROOT, AlphaBalance::from(1_000_000 * TAO));
    }
    let hotkey = U256::from(hotkey);
    let _ = SubtensorModule::create_account_if_non_existent(&U256::from(8_100), &hotkey);
    register_on_root(&hotkey, uid);
    hotkey
}

fn root_staked(validator: &U256) -> u64 {
    <Staking as RailsStaking<U256>>::root_staked(&vault(), validator).into()
}

fn stake_root(validator: &U256, tao: u64) -> Result<u64, sp_runtime::DispatchError> {
    <Staking as RailsStaking<U256>>::stake_root(&vault(), validator, tao.into()).map(u64::from)
}

fn unstake_root(validator: &U256, tao: u64) -> Result<u64, sp_runtime::DispatchError> {
    <Staking as RailsStaking<U256>>::unstake_root(&vault(), validator, tao.into()).map(u64::from)
}

/// A validator basket of the rails stakes TAO at root validators. Root has no pool: a
/// stake and an unstake there are one for one.
#[test]
fn the_vault_stakes_on_root_one_for_one_and_takes_it_back() {
    new_test_ext(1).execute_with(|| {
        let validator = root_validator(8_001, 0);
        assert!(<Staking as RailsStaking<U256>>::is_root_validator(
            &validator
        ));
        assert!(!<Staking as RailsStaking<U256>>::is_root_validator(
            &U256::from(8_002)
        ));
        fund_vault(100 * TAO);

        // Staking keeps the existential deposit in the account that pays, once.
        let first = 100 * TAO - existential_deposit();
        assert_eq!(stake_root(&validator, 100 * TAO), Ok(first));
        assert_eq!(root_staked(&validator), first);
        assert_eq!(vault_balance(), existential_deposit());

        assert_eq!(unstake_root(&validator, 30 * TAO), Ok(30 * TAO));
        assert_eq!(root_staked(&validator), first - 30 * TAO);
        assert_eq!(vault_balance(), existential_deposit() + 30 * TAO);
        assert_eq!(stake_root(&validator, 30 * TAO), Ok(30 * TAO));

        // The hub is never paid for less than it asked: more than is staked is refused.
        assert_noop!(
            unstake_root(&validator, first + 1),
            Error::<Test>::NotEnoughStakeToWithdraw
        );
        assert_eq!(unstake_root(&validator, first), Ok(first));
        assert_eq!(root_staked(&validator), 0);
        assert_eq!(vault_balance(), 100 * TAO);
    });
}

#[test]
fn a_stake_on_root_is_the_least_stake_or_more() {
    new_test_ext(1).execute_with(|| {
        let validator = root_validator(8_001, 0);
        let least: u64 = <Staking as RailsStaking<U256>>::min_root_stake().into();
        assert_eq!(least, DefaultMinStake::<Test>::get().to_u64());
        fund_vault(10 * TAO);

        assert_noop!(
            stake_root(&validator, least - 1),
            Error::<Test>::AmountTooLow
        );
        assert_eq!(stake_root(&validator, least), Ok(least));
        assert_eq!(stake_root(&validator, TAO), Ok(TAO));
        // Less than the least is unstaked only if it is all that is staked there.
        assert_noop!(
            unstake_root(&validator, least - 1),
            Error::<Test>::AmountTooLow
        );
        assert_eq!(unstake_root(&validator, TAO + 1), Ok(TAO + 1));
        assert_eq!(unstake_root(&validator, least - 1), Ok(least - 1));
        assert_eq!(root_staked(&validator), 0);
    });
}

/// The vault is a nominator at a root validator. An unstake that leaves less than the
/// smallest nomination takes that rest too, and the hub is told all that it got.
#[test]
fn an_unstake_on_root_that_leaves_a_small_nomination_takes_it_too() {
    new_test_ext(1).execute_with(|| {
        let validator = root_validator(8_001, 0);
        // As on mainnet: the smallest nomination is ten times the least stake.
        SubtensorModule::set_nominator_min_required_stake(10_000_000);
        let smallest = SubtensorModule::get_nominator_min_required_stake();
        assert_eq!(smallest, 10 * DefaultMinStake::<Test>::get().to_u64());
        fund_vault(existential_deposit() + 2 * TAO);
        assert_eq!(stake_root(&validator, 2 * TAO), Ok(2 * TAO));

        // The smallest nomination may stay.
        assert_eq!(unstake_root(&validator, TAO), Ok(TAO));
        assert_eq!(root_staked(&validator), TAO);
        assert_eq!(unstake_root(&validator, TAO - smallest), Ok(TAO - smallest));
        assert_eq!(root_staked(&validator), smallest);

        // One rao less may not: the rest leaves with what was asked for.
        assert_eq!(stake_root(&validator, TAO), Ok(TAO));
        assert_eq!(unstake_root(&validator, TAO + 1), Ok(TAO + smallest));
        assert_eq!(root_staked(&validator), 0);
        assert_eq!(vault_balance(), existential_deposit() + 2 * TAO);
    });
}

/// What the vault's stake on root earns is a part of the validator's fund of subnet
/// alpha. A claim sells that part for TAO and stakes it on root at the validator.
#[test]
fn a_claim_on_root_stakes_what_the_vault_earned() {
    new_test_ext(1).execute_with(|| {
        let owner_coldkey = U256::from(OWNER_COLDKEY);
        let hotkey = U256::from(OWNER_HOTKEY);
        // A subnet with a deep pool that the validator validates.
        let netuid = add_dynamic_network(&hotkey, &owner_coldkey);
        remove_owner_registration_stake(netuid);
        fund_pool(netuid);
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &owner_coldkey,
            netuid,
            10_000_000u64.into(),
        );
        SubtensorModule::set_tao_weight(u64::MAX);
        zero_claim_threshold();
        let validator = root_validator(OWNER_HOTKEY, 0);
        assert_eq!(validator, hotkey);

        fund_vault(existential_deposit() + 2 * TAO);
        assert_eq!(stake_root(&validator, 2 * TAO), Ok(2 * TAO));

        // An epoch pays the validator root dividends: they are in its fund.
        SubtensorModule::distribute_emission(
            netuid,
            AlphaBalance::ZERO,
            AlphaBalance::ZERO,
            1_000_000u64.into(),
            AlphaBalance::ZERO,
        );
        flush_baskets();
        assert!(SubtensorModule::get_basket_owed_shares(&validator, &vault()) > 0);

        let declared = <Staking as RailsStaking<U256>>::claim_root_weight(&validator);
        let claim = <Staking as RailsStaking<U256>>::claim_root(&vault(), &validator).unwrap();
        assert!(claim.weight.all_lte(declared) && !claim.weight.is_zero());
        assert!(claim.used_up);
        let earned = root_staked(&validator) - 2 * TAO;
        assert!(earned > 0);
        // The TAO is staked: none of it rests in the vault's balance.
        assert_eq!(vault_balance(), existential_deposit());

        // Until the stake earns again, a claim finds no more than what rounding left.
        assert_ok!(<Staking as RailsStaking<U256>>::claim_root(
            &vault(),
            &validator
        ));
        assert!(root_staked(&validator) - (2 * TAO + earned) <= 1);
    });
}

/// The staking pallet does not carry out a claim that would pay less than its least. Such
/// a claim uses up nothing: the vault is still owed all that it earned. A claim that the
/// pallet carries out uses up all of it. The hub must know which: it lets no harvest
/// stand that used up what a basket earned for less than the hub's own least.
#[test]
fn a_claim_says_whether_it_used_up_what_the_vault_earned() {
    new_test_ext(1).execute_with(|| {
        let owner_coldkey = U256::from(OWNER_COLDKEY);
        let hotkey = U256::from(OWNER_HOTKEY);
        let netuid = add_dynamic_network(&hotkey, &owner_coldkey);
        remove_owner_registration_stake(netuid);
        fund_pool(netuid);
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &owner_coldkey,
            netuid,
            10_000_000u64.into(),
        );
        SubtensorModule::set_tao_weight(u64::MAX);
        let validator = root_validator(OWNER_HOTKEY, 0);
        fund_vault(existential_deposit() + 2 * TAO);
        assert_eq!(stake_root(&validator, 2 * TAO), Ok(2 * TAO));
        let claim = || <Staking as RailsStaking<U256>>::claim_root(&vault(), &validator).unwrap();
        let owed = || SubtensorModule::get_basket_owed_shares(&validator, &vault());

        // The vault has earned nothing yet.
        assert!(!claim().used_up);

        SubtensorModule::distribute_emission(
            netuid,
            AlphaBalance::ZERO,
            AlphaBalance::ZERO,
            1_000_000u64.into(),
            AlphaBalance::ZERO,
        );
        flush_baskets();
        let earned = owed();
        assert!(earned > 0);

        // The pallet's least for a claim is above what the vault earned.
        RootClaimableThreshold::<Test>::insert(NetUid::ROOT, I96F32::from_num(TAO));
        assert!(!claim().used_up);
        assert_eq!((owed(), root_staked(&validator)), (earned, 2 * TAO));

        zero_claim_threshold();
        assert!(claim().used_up);
        // No more is owed than what rounding left.
        assert!(owed() <= 1);
        assert!(root_staked(&validator) > 2 * TAO);
    });
}

/// A basket takes its stake from a validator that leaves it. What the stake earned there
/// is still owed to the vault. A claim after the unstake stakes it at the validator, and
/// all of it leaves again, however little it is: the hub takes it to the basket's
/// account.
#[test]
fn what_a_vault_earned_is_claimed_after_its_stake_left() {
    new_test_ext(1).execute_with(|| {
        let owner_coldkey = U256::from(OWNER_COLDKEY);
        let hotkey = U256::from(OWNER_HOTKEY);
        let netuid = add_dynamic_network(&hotkey, &owner_coldkey);
        remove_owner_registration_stake(netuid);
        fund_pool(netuid);
        mock_increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &owner_coldkey,
            netuid,
            10_000_000u64.into(),
        );
        SubtensorModule::set_tao_weight(u64::MAX);
        zero_claim_threshold();
        let validator = root_validator(OWNER_HOTKEY, 0);

        fund_vault(existential_deposit() + 2 * TAO);
        assert_eq!(stake_root(&validator, 2 * TAO), Ok(2 * TAO));
        SubtensorModule::distribute_emission(
            netuid,
            AlphaBalance::ZERO,
            AlphaBalance::ZERO,
            1_000_000u64.into(),
            AlphaBalance::ZERO,
        );
        flush_baskets();

        // The stake leaves before anyone claims.
        assert_eq!(unstake_root(&validator, 2 * TAO), Ok(2 * TAO));
        assert_eq!(root_staked(&validator), 0);
        assert!(SubtensorModule::get_basket_owed_shares(&validator, &vault()) > 0);
        // The validator stays in the vault's list while it owes the vault.
        assert_eq!(StakingHotkeys::<Test>::get(vault()), vec![validator]);

        assert_ok!(<Staking as RailsStaking<U256>>::claim_root(
            &vault(),
            &validator
        ));
        let earned = root_staked(&validator);
        let least: u64 = <Staking as RailsStaking<U256>>::min_root_stake().into();
        assert!(earned > 0 && earned < least, "{earned}");
        assert_eq!(vault_balance(), existential_deposit() + 2 * TAO);

        // Less than the least stake, and all of it leaves.
        assert_eq!(unstake_root(&validator, earned), Ok(earned));
        assert_eq!(root_staked(&validator), 0);
        assert_eq!(vault_balance(), existential_deposit() + 2 * TAO + earned);
    });
}

// ---------------------------------------------------------------- the hub's accounts

/// The account of a basket of the hub, as the hub derives it.
fn basket_account(basket: u16) -> U256 {
    HUB_PALLET_ID.into_sub_account_truncating((BASKET_ACCOUNT_TAG, basket))
}

/// `sender` stakes `tao` on root at `validator`, and sends that stake to `receiver`.
fn send_root_stake(
    sender: &U256,
    receiver: &U256,
    validator: &U256,
    tao: u64,
) -> sp_runtime::DispatchResult {
    add_balance_to_coldkey_account(sender, TaoBalance::from(tao));
    <Staking as RailsStaking<U256>>::stake_root(sender, validator, tao.into())?;
    SubtensorModule::do_transfer_stake(
        RuntimeOrigin::signed(*sender),
        *receiver,
        *validator,
        NetUid::ROOT,
        NetUid::ROOT,
        AlphaBalance::from(tao),
    )
}

/// Each unstake of a vault reads the stake at every hotkey that the vault stakes at. An
/// account of the hub has no key to refuse new hotkeys with, so the staking pallet
/// refuses for it: no other account sends it stake.
#[test]
fn no_other_account_adds_a_staking_hotkey_to_an_account_of_the_hub() {
    new_test_ext(1).execute_with(|| {
        let validator = root_validator(8_001, 0);
        let other = root_validator(8_002, 1);
        let hub = basket_account(7);
        let sender = U256::from(8_200);
        add_balance_to_coldkey_account(&sender, TaoBalance::from(existential_deposit()));
        assert!(SubtensorModule::account_rejects_staking_hotkey_growth(&hub));
        // An account that is not the hub's refuses nothing unless it sets its flag.
        assert!(!SubtensorModule::account_rejects_staking_hotkey_growth(
            &vault()
        ));
        assert_ok!(send_root_stake(&sender, &vault(), &validator, TAO));

        assert_eq!(
            send_root_stake(&sender, &hub, &validator, TAO),
            Err(Error::<Test>::CannotUseSystemAccount.into())
        );
        assert!(StakingHotkeys::<Test>::get(hub).is_empty());

        // The hub's account stakes at the validator itself. No other account adds to that
        // stake either: a gift would be a position that the hub does not count.
        add_balance_to_coldkey_account(&hub, TaoBalance::from(existential_deposit() + 5 * TAO));
        assert_ok!(<Staking as RailsStaking<U256>>::stake_root(
            &hub,
            &validator,
            (5 * TAO).into()
        ));
        assert_eq!(
            send_root_stake(&sender, &hub, &validator, TAO),
            Err(Error::<Test>::CannotUseSystemAccount.into())
        );
        assert_eq!(StakingHotkeys::<Test>::get(hub), vec![validator]);
        assert_eq!(
            u64::from(<Staking as RailsStaking<U256>>::root_staked(
                &hub, &validator
            )),
            5 * TAO
        );
        assert_eq!(
            send_root_stake(&sender, &hub, &other, TAO),
            Err(Error::<Test>::CannotUseSystemAccount.into())
        );
        assert_eq!(StakingHotkeys::<Test>::get(hub), vec![validator]);
    });
}

/// A swap of a coldkey gives the destination all that the source has: its stake, and
/// also the hotkeys and subnets that it owns. What those earn is staked for their owner
/// with no check. So no coldkey is swapped into an account of the hub, by any of the
/// three ways to swap.
#[test]
fn no_coldkey_is_swapped_into_an_account_of_the_hub() {
    new_test_ext(1).execute_with(|| {
        let hub = basket_account(7);
        // The source owns a hotkey and stakes nowhere, as after it unstaked all that it
        // had there: the check of the destination's list of staking hotkeys finds
        // nothing to refuse.
        let source = U256::from(8_400);
        let owned = U256::from(8_401);
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &source, &owned
        ));
        StakingHotkeys::<Test>::remove(source);
        let cost = SubtensorModule::get_key_swap_cost();
        add_balance_to_coldkey_account(&source, cost + ExistentialDeposit::get());

        // An announcement of the older kind names only a hash. The swap is refused when
        // it is carried out.
        let hash = <Test as frame_system::Config>::Hashing::hash_of(&hub);
        ColdkeySwapAnnouncements::<Test>::insert(source, (System::block_number(), hash));
        run_to_block(System::block_number() + ColdkeySwapAnnouncementDelay::<Test>::get() + 1);
        crate::assert_noop_ignore_postinfo!(
            SubtensorModule::swap_coldkey_announced(RuntimeOrigin::signed(source), hub),
            Error::<Test>::CannotUseSystemAccount
        );

        // Root's own swap is refused too.
        assert_err!(
            SubtensorModule::do_swap_coldkey(&source, &hub),
            Error::<Test>::CannotUseSystemAccount
        );
        assert_eq!(Owner::<Test>::get(owned), source);
        assert!(OwnedHotkeys::<Test>::get(hub).is_empty());
        // A swap into an account that is not the hub's is not refused for this reason.
        assert_ok!(SubtensorModule::do_swap_coldkey(
            &source,
            &U256::from(8_402)
        ));
    });
}

/// The accounts of the tUSD/TAO pool have no key either. A swap of a coldkey moves the
/// source's tUSD and pool shares to the destination, so a swap into the pool's account or
/// into the account that owns the protocol's liquidity would leave them to nobody. No
/// coldkey is swapped into them, by any of the three ways to swap.
#[test]
fn no_coldkey_is_swapped_into_an_account_of_the_pool() {
    new_test_ext(1).execute_with(|| {
        let reserves: U256 = LIQUIDITY_BOOK_PALLET_ID.into_account_truncating();
        let protocol: U256 = LIQUIDITY_BOOK_PALLET_ID.into_sub_account_truncating(*b"prot");
        let source = U256::from(8_600);
        let cost = SubtensorModule::get_key_swap_cost();
        add_balance_to_coldkey_account(&source, cost + ExistentialDeposit::get());

        for pool in [reserves, protocol] {
            assert!(is_pool_account(&pool));
            // An announcement that named its destination in clear was refused at once.
            assert_eq!(
                SubtensorModule::seed_coldkey_swap_v2_announcement(&source, &pool),
                Err(Error::<Test>::CannotUseSystemAccount)
            );
            // An announcement of the older kind names only a hash. The swap is refused
            // when it is carried out.
            let hash = <Test as frame_system::Config>::Hashing::hash_of(&pool);
            ColdkeySwapAnnouncements::<Test>::insert(source, (System::block_number(), hash));
            run_to_block(System::block_number() + ColdkeySwapAnnouncementDelay::<Test>::get() + 1);
            crate::assert_noop_ignore_postinfo!(
                SubtensorModule::swap_coldkey_announced(RuntimeOrigin::signed(source), pool),
                Error::<Test>::CannotUseSystemAccount
            );
            ColdkeySwapAnnouncements::<Test>::remove(source);
            // Root's own swap is refused too.
            assert_err!(
                SubtensorModule::do_swap_coldkey(&source, &pool),
                Error::<Test>::CannotUseSystemAccount
            );
        }
        // An account of another pallet is not the pool's.
        let other: U256 = frame_support::PalletId(*b"bt/other").into_account_truncating();
        assert!(!is_pool_account(&other));
        assert!(!is_pool_account(&basket_account(7)));
        assert!(!is_pool_account(&U256::from(8_601)));
    });
}

/// The two vaults of the hub and the TAO hotkey are hashes, not accounts that a pallet
/// derives, and they are the protocol's all the same: no coldkey is swapped into them,
/// sends them stake or takes them as its hotkey. And another pallet, which may own a
/// derived hotkey, gets no index hotkey.
#[test]
fn the_hashed_accounts_of_the_hub_are_accounts_of_the_protocol() {
    new_test_ext(1).execute_with(|| {
        let known = |bytes: [u8; 32]| U256::decode(&mut &bytes[..]).unwrap();
        let tao_hotkey = known(TAO_HOTKEY_ACCOUNT);
        let validator = root_validator(8_001, 0);
        let source = U256::from(8_900);
        let cost = SubtensorModule::get_key_swap_cost();
        add_balance_to_coldkey_account(&source, cost + ExistentialDeposit::get());

        for account in [
            known(TAO_VAULT_ACCOUNT),
            known(ALPHA_VAULT_ACCOUNT),
            tao_hotkey,
        ] {
            assert!(SubtensorModule::is_system_account(&account));
            assert_err!(
                SubtensorModule::do_swap_coldkey(&source, &account),
                Error::<Test>::CannotUseSystemAccount
            );
            assert_eq!(
                send_root_stake(&source, &account, &validator, TAO),
                Err(Error::<Test>::CannotUseSystemAccount.into())
            );
            assert_noop!(
                SubtensorModule::try_associate_hotkey(RuntimeOrigin::signed(source), account),
                Error::<Test>::CannotUseSystemAccount
            );
        }

        let pallet: U256 = frame_support::PalletId(*b"bt/other").into_account_truncating();
        let derived: U256 =
            frame_support::PalletId(*b"bt/other").into_sub_account_truncating(*b"hkey");
        assert_ok!(SubtensorModule::create_account_if_non_existent(
            &pallet, &derived
        ));
        for index in [SubtensorModule::index_hotkey(NetUid::from(1)), tao_hotkey] {
            assert_noop!(
                SubtensorModule::create_account_if_non_existent(&pallet, &index),
                Error::<Test>::CannotUseSystemAccount
            );
            // Nor does a coldkey that claimed it before the upgrade register it.
            Owner::<Test>::insert(index, source);
            assert_err!(
                SubtensorModule::do_register_network(
                    RuntimeOrigin::signed(source),
                    &index,
                    1,
                    None
                ),
                Error::<Test>::CannotUseSystemAccount
            );
        }
    });
}

/// A rise of the nominator minimum sweeps the nominations below it, but not the stake of
/// an account of the hub. The hub books the stake of each basket and refuses every order
/// of a basket whose validators hold less than it booked: a sweep would freeze it.
#[test]
fn a_rise_of_the_nominator_minimum_leaves_the_stake_of_the_hub() {
    new_test_ext(1).execute_with(|| {
        let validator = root_validator(8_001, 0);
        let hub = basket_account(7);
        let nominator = U256::from(8_700);
        for account in [hub, nominator] {
            add_balance_to_coldkey_account(
                &account,
                TaoBalance::from(existential_deposit() + 5 * TAO),
            );
            assert_ok!(<Staking as RailsStaking<U256>>::stake_root(
                &account,
                &validator,
                (5 * TAO).into()
            ));
        }
        let staked = |account: &U256| -> u64 {
            <Staking as RailsStaking<U256>>::root_staked(account, &validator).into()
        };
        let hub_staked = staked(&hub);
        assert!(hub_staked > 0);
        assert!(staked(&nominator) > 0);

        // What `sudo_set_nominator_min_required_stake` does when the minimum rises.
        SubtensorModule::set_nominator_min_required_stake(10 * TAO);
        SubtensorModule::clear_small_nominations();

        assert_eq!(staked(&nominator), 0);
        assert_eq!(staked(&hub), hub_staked);

        // The hub's own unstake still takes what it leaves below the minimum with it.
        assert_ok!(<Staking as RailsStaking<U256>>::unstake_root(
            &hub,
            &validator,
            TAO.into()
        ));
        assert_eq!(staked(&hub), 0);
    });
}

/// An account that refuses hotkeys from others still takes stake at a hotkey that it
/// owns. An account of the hub does not: a hotkey that came to it before this runtime,
/// by a swap of a coldkey, must not open its list.
#[test]
fn an_account_of_the_hub_takes_no_stake_at_a_hotkey_that_it_was_given() {
    new_test_ext(1).execute_with(|| {
        let validator = root_validator(8_001, 0);
        let hub = basket_account(7);
        // As a swap of a coldkey before this runtime left it.
        Owner::<Test>::insert(validator, hub);
        OwnedHotkeys::<Test>::insert(hub, vec![validator]);
        assert!(SubtensorModule::coldkey_owns_hotkey(&hub, &validator));

        let sender = U256::from(8_200);
        add_balance_to_coldkey_account(&sender, TaoBalance::from(existential_deposit()));
        assert_eq!(
            send_root_stake(&sender, &hub, &validator, TAO),
            Err(Error::<Test>::CannotUseSystemAccount.into())
        );
        assert!(StakingHotkeys::<Test>::get(hub).is_empty());

        // An account with a key that set the flag takes stake at its own hotkey.
        let keyed = U256::from(8_500);
        let own = root_validator(8_501, 1);
        Owner::<Test>::insert(own, keyed);
        AccountFlags::<Test>::insert(keyed, ACCOUNT_FLAGS_REJECT_STAKING_HOTKEY_GROWTH);
        assert_ok!(send_root_stake(&sender, &keyed, &own, TAO));
        assert_eq!(
            send_root_stake(&sender, &keyed, &validator, TAO),
            Err(Error::<Test>::AccountRejectsStakingHotkeyGrowth.into())
        );
    });
}

/// The account of a basket has no key: it cannot take its stake from one hotkey to make
/// room for another. Each unstake of it reads its whole list, and the hub declares the
/// weight of that for a list of [`BASKET_MAX_STAKING_HOTKEYS`]. So the staking pallet
/// lets the list of such an account grow no further.
#[test]
fn the_account_of_a_basket_stakes_at_no_more_hotkeys_than_its_cap() {
    new_test_ext(1).execute_with(|| {
        let validator = root_validator(8_001, 0);
        let other = root_validator(8_002, 1);
        let hub = basket_account(7);
        assert_eq!(
            SubtensorModule::max_staking_hotkeys(&hub),
            BASKET_MAX_STAKING_HOTKEYS
        );
        // The vault of a subnet stakes at one hotkey, its index hotkey. It has the cap of
        // every coldkey, and so has an account that is not the hub's.
        let subnet_vault: U256 = HUB_PALLET_ID.into_sub_account_truncating((*b"vlt/", 2u16));
        for account in [subnet_vault, vault()] {
            assert_eq!(
                SubtensorModule::max_staking_hotkeys(&account),
                MAX_STAKING_HOTKEYS
            );
        }
        let stake = |account: &U256, at: &U256| {
            <Staking as RailsStaking<U256>>::stake_root(account, at, TAO.into())
        };
        add_balance_to_coldkey_account(&hub, TaoBalance::from(existential_deposit() + 10 * TAO));

        // One place is left: the account stakes at the first validator.
        let mut list: Vec<U256> = (0..u64::from(BASKET_MAX_STAKING_HOTKEYS) - 1)
            .map(|place| U256::from(20_000 + place))
            .collect();
        StakingHotkeys::<Test>::insert(hub, list.clone());
        assert_ok!(stake(&hub, &validator));
        assert_eq!(
            StakingHotkeys::<Test>::get(hub).len(),
            BASKET_MAX_STAKING_HOTKEYS as usize
        );
        // The list is full. The account stakes more where it stakes already, and
        // nowhere else.
        assert_ok!(stake(&hub, &validator));
        assert_noop!(stake(&hub, &other), Error::<Test>::TooManyStakingHotkeys);

        // An account with a key has the cap of every coldkey.
        fund_vault(existential_deposit() + 10 * TAO);
        list.push(validator);
        StakingHotkeys::<Test>::insert(vault(), list);
        assert_ok!(stake(&vault(), &other));
    });
}

/// The hub opens a basket only at an account that stakes nowhere and owns no hotkey.
#[test]
fn an_account_is_unused_while_it_stakes_nowhere_and_owns_no_hotkey() {
    new_test_ext(1).execute_with(|| {
        let validator = root_validator(8_001, 0);
        let unused = <Staking as RailsStaking<U256>>::is_unused;
        assert!(unused(&vault()));
        // The coldkey of the validator owns a hotkey.
        assert!(!unused(&U256::from(8_100)));

        fund_vault(existential_deposit() + 5 * TAO);
        assert_eq!(stake_root(&validator, 5 * TAO), Ok(5 * TAO));
        assert!(!unused(&vault()));

        // All of the stake leaves, and the hotkey leaves the list.
        assert_eq!(unstake_root(&validator, 5 * TAO), Ok(5 * TAO));
        assert!(unused(&vault()));
    });
}

/// What an unstake reads on top of the benchmarks: the stake at each hotkey of the
/// vault's list, for the list as it is and the hotkeys that the hub can still add.
#[test]
fn the_weight_of_an_unstake_follows_the_vaults_list_of_hotkeys() {
    new_test_ext(1).execute_with(|| {
        let walk = <Staking as RailsStaking<U256>>::unstake_walk_weight;
        let reads = |entries: u64| {
            <Test as frame_system::Config>::DbWeight::get()
                .reads(entries * STAKING_HOTKEYS_WALK_READS_PER_ENTRY + 2)
        };
        assert_eq!(walk(&vault(), 0), reads(0));
        assert_eq!(walk(&vault(), 8), reads(8));

        fund_vault(existential_deposit() + 10 * TAO);
        for (uid, hotkey) in [8_001, 8_002, 8_003].into_iter().enumerate() {
            let validator = root_validator(hotkey, uid as u16);
            assert_eq!(stake_root(&validator, 2 * TAO), Ok(2 * TAO));
        }
        assert_eq!(walk(&vault(), 0), reads(3));
        assert_eq!(walk(&vault(), 8), reads(11));
        // Another account has its own list.
        assert_eq!(walk(&U256::from(8_300), 1), reads(1));

        // The list of a basket's account grows no further than its cap, so the walk of
        // the longest such list bounds the walk of any.
        let bound = <Staking as RailsStaking<U256>>::unstake_walk_bound();
        assert_eq!(bound, reads(u64::from(BASKET_MAX_STAKING_HOTKEYS)));
        let hub = basket_account(7);
        assert_eq!(walk(&hub, 8), reads(8));
        assert_eq!(walk(&hub, 1_000), bound);
        let listed = |length: u64| (0..length).map(U256::from).collect::<Vec<_>>();
        StakingHotkeys::<Test>::insert(hub, listed(60));
        assert_eq!(walk(&hub, 0), reads(60));
        assert_eq!(walk(&hub, 8), bound);
        // A list that is longer than the cap is read as it is.
        StakingHotkeys::<Test>::insert(hub, listed(100));
        assert_eq!(walk(&hub, 8), reads(100));

        // A leg on root is no lighter than a stake or an unstake that an account signs.
        let leg = <Staking as RailsStaking<U256>>::root_leg_weight();
        assert!(leg.all_gte(<Test as Config>::WeightInfo::add_stake()));
        assert!(leg.all_gte(<Test as Config>::WeightInfo::remove_stake()));
    });
}

/// A vault of the hub stakes on root with every purchase: the hold of root stake would
/// keep its holders from redeeming. Nor does an account of the hub take locked alpha,
/// whatever its flags say.
#[test]
fn an_account_of_the_hub_redeems_without_the_root_hold_and_takes_no_locked_alpha() {
    new_test_ext(1).execute_with(|| {
        let validator = root_validator(8_001, 0);
        let hub = basket_account(7);
        RootStakeUnlockInterval::<Test>::put(100);
        add_balance_to_coldkey_account(&hub, TaoBalance::from(existential_deposit() + 5 * TAO));
        assert_ok!(<Staking as RailsStaking<U256>>::stake_root(
            &hub,
            &validator,
            (5 * TAO).into()
        ));
        assert_ok!(<Staking as RailsStaking<U256>>::unstake_root(
            &hub,
            &validator,
            TAO.into()
        ));
        AccountFlags::<Test>::insert(hub, ACCOUNT_FLAGS_ACCEPT_LOCKED_ALPHA);
        assert!(SubtensorModule::account_rejects_locked_alpha(&hub));
    });
}
