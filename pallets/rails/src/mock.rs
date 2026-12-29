#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used
)]

use frame_support::{
    Blake2_128Concat, PalletId, assert_ok, derive_impl, parameter_types, storage_alias,
    traits::{
        EitherOfDiverse,
        fungible::{Inspect, Mutate},
        tokens::{Fortitude, Preservation},
    },
    weights::Weight,
};
use frame_system::EnsureRoot;
use sp_core::{H160, H256};
use sp_runtime::{
    AccountId32, BuildStorage, DispatchError, Permill, TokenError, traits::IdentityLookup,
};
use subtensor_runtime_common::{
    AlphaBalance, GammaBalance, NetUid, TaoBalance, TusdBalance,
    rails::{
        BASKET_MAX_STAKING_HOTKEYS, BridgedPayment, ChainLimits, HUB_PALLET_ID, OriginChain, Payer,
        RootClaim, StableAsset,
    },
};

use crate::{EnsureGuardian, RailsStaking, SubnetStatus};

type Block = frame_system::mocking::MockBlock<Test>;

frame_support::construct_runtime!(
    pub enum Test {
        System: frame_system = 1,
        Balances: pallet_balances = 2,
        Timestamp: pallet_timestamp = 3,
        Tusd: pallet_tusd = 4,
        Pool: pallet_liquidity_book = 5,
        Rails: crate = 6,
    }
);

/// As wide as the runtime's: the hub derives several accounts from one pallet id, and they
/// are distinct only in an account id with room for the suffix.
pub type AccountId = AccountId32;

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
    type Block = Block;
    type AccountId = AccountId;
    type Lookup = IdentityLookup<AccountId>;
    type AccountData = pallet_balances::AccountData<TaoBalance>;
}

pub const fn account(seed: u8) -> AccountId {
    AccountId32::new([seed; 32])
}

/// One TAO, one tUSD, one alpha, one share or one gamma.
pub const UNIT: u64 = 1_000_000_000;
pub const EXISTENTIAL_DEPOSIT: u64 = 500;
pub const TWAP_PERIOD: u32 = 10;
pub const MAX_OUTBOX: u32 = 8;
/// The pool of a subnet whose pool a test did not set: deep enough for any market rule.
pub const DEEP_POOL: (u64, u64) = (1_000_000 * UNIT, 2_000_000 * UNIT);
/// The netuids that the mock's subnets can have.
pub const NETUID_BOUND: u16 = 128;
/// The hub's Hyperlane domain in the mock.
pub const HUB_DOMAIN: u32 = 964;
pub const RECEIPTS_KEPT: u64 = 4;
/// The blocks over which a rate window of a chain's limits refills.
pub const LIMIT_PERIOD: u32 = 100;

/// The account that may only pause.
pub const GUARDIAN: AccountId = account(51);
/// The pool's first liquidity provider.
pub const PROVIDER: AccountId = account(52);
/// Where the mock staking keeps the TAO that is staked or spent.
pub const SUBNET_POOL: AccountId = account(53);

/// What the mock staking answers for a netuid without a live subnet.
pub const NOT_LIVE: DispatchError = DispatchError::Unavailable;
/// What it answers for a service that takes no credits.
pub const NO_SERVICE: DispatchError = DispatchError::CannotLookup;
/// What it answers for a stake or an unstake on root of less than the least.
pub const TOO_LITTLE: DispatchError = DispatchError::Exhausted;
/// Why the mock refuses a stake at one hotkey more than the account of a basket may have.
pub const TOO_MANY: DispatchError = DispatchError::TooManyConsumers;
/// Why a claim on root fails in the mock.
pub const CLAIM_FAILS: DispatchError = DispatchError::Corruption;
/// The weights that the mock staking reports, in units of execution time.
pub const CLAIM_WEIGHT: u64 = 2_000;
pub const WALK_WEIGHT_PER_HOTKEY: u64 = 1_000;
/// The most hotkeys that the account of a basket comes to stake at, as the staking pallet
/// has it.
pub const MOST_STAKING_HOTKEYS: u64 = BASKET_MAX_STAKING_HOTKEYS as u64;
pub const ROOT_LEG_WEIGHT: u64 = 3_000;

/// The bridge to Base: Hyperlane domain 8453, with the portal below.
pub const BASE: u32 = 8453;
/// A second bridge, to Ethereum.
pub const ETHEREUM: u32 = 1;
/// A bridge that only funds test accounts with tUSD.
pub const FAUCET: u32 = 999;

/// The alpha that the mock staking pays for one TAO, on every subnet.
pub const ALPHA_PER_TAO: u64 = 2;
/// The oracle's TAO price in the mock: 400 dollars.
pub const ORACLE_PRICE: u64 = 400 * UNIT;

/// The chain of the bridge to Base.
pub const BASE_CHAIN: OriginChain = OriginChain::Evm(8453);
/// The chain of the bridge to Ethereum.
pub const ETHEREUM_CHAIN: OriginChain = OriginChain::Evm(1);

/// Limits that no test reaches by accident. The tests of the limits set their own.
pub const WIDE_LIMITS: ChainLimits = ChainLimits {
    escrow_cap: TusdBalance::new(u64::MAX / 4),
    per_message: TusdBalance::new(u64::MAX / 4),
    chain_hourly: TusdBalance::new(u64::MAX / 4),
    netuid_hourly: TusdBalance::new(u64::MAX / 4),
    min_deposit: TusdBalance::new(0),
    basket_hourly: TusdBalance::new(u64::MAX / 4),
    basket_cap: TusdBalance::new(u64::MAX / 4),
};

/// Where the mock staking keeps the TAO that is staked on root.
pub const ROOT_POOL: AccountId = account(54);
/// The least TAO that the mock staking moves on root in one step: as the chain's.
pub const MIN_ROOT_STAKE: u64 = 2_000_000;
/// The smallest nomination: an unstake that leaves less at a validator pays that rest
/// out with it, as the subtensor pallet clears a small nomination.
pub const MIN_ROOT_NOMINATION: u64 = 10 * MIN_ROOT_STAKE;
/// The blocks of a basket period in the mock.
pub const BASKET_PERIOD: u32 = 200;
/// The least that a harvest at a validator of a basket's list must bring.
pub const MIN_HARVEST: u64 = UNIT / 10;

/// The payer that `address` is on Base.
pub fn on_base(address: H160) -> Payer<AccountId> {
    Payer::Evm {
        chain_id: 8453,
        address,
    }
}

pub fn portal(bridge: u32) -> H256 {
    H256::repeat_byte(bridge as u8)
}

parameter_types! {
    pub const ExistentialDeposit: TaoBalance = TaoBalance::new(EXISTENTIAL_DEPOSIT);
    pub const MinBalance: TusdBalance = TusdBalance::new(10_000_000);
    pub const PoolPalletId: PalletId = PalletId(*b"sn/cpool");
    pub const RailsPalletId: PalletId = HUB_PALLET_ID;
    pub const BinStep: u16 = 20;
    pub const MaxBinsPerSwap: u32 = 256;
    pub const MaxBins: u32 = 1_024;
    pub const MaxBinsPerCall: u32 = 256;
    pub const TwapPeriod: u32 = TWAP_PERIOD;
    pub const MaxOutbox: u32 = MAX_OUTBOX;
    pub const HubDomain: u32 = HUB_DOMAIN;
    pub const MaxAttestationsPerBlock: u32 = 64;
    pub const ReceiptsKept: u64 = RECEIPTS_KEPT;
    pub const LimitPeriod: u32 = LIMIT_PERIOD;
    pub const BasketPeriod: u32 = BASKET_PERIOD;
    pub const MinHarvest: TaoBalance = TaoBalance::new(MIN_HARVEST);
    // The tests of a round trip set the fee: every other test counts what it moves whole.
    pub const DefaultTusdFee: u16 = 0;
}

// The mock staking keeps its state in storage, as the subtensor pallet does: an order that
// is refunded must take its staking back with everything else.

/// The subnets the mock staking knows: whether each lives, and the name it published.
#[storage_alias]
pub type Subnets = StorageMap<MockStaking, Blake2_128Concat, NetUid, (u8, u64, Vec<u8>)>;
/// The alpha each vault has staked.
#[storage_alias]
pub type Staked = StorageMap<
    MockStaking,
    Blake2_128Concat,
    (AccountId, NetUid),
    u64,
    frame_support::pallet_prelude::ValueQuery,
>;
/// The index hotkeys opened, with their owner.
/// The block in which each subnet was registered. None: block 0.
#[storage_alias]
pub type RegisteredAt = StorageMap<MockStaking, Blake2_128Concat, NetUid, u64>;
/// The TAO and the alpha in each subnet's pool. None: [`DEEP_POOL`].
#[storage_alias]
pub type Pools = StorageMap<MockStaking, Blake2_128Concat, NetUid, (u64, u64)>;
#[storage_alias]
pub type OpenedIndexes = StorageMap<MockStaking, Blake2_128Concat, NetUid, AccountId>;
/// The owner that the TAO hotkey of the rails was opened for.
#[storage_alias]
pub type TaoIndexOwner = StorageValue<MockStaking, AccountId>;
/// The services that take credits.
#[storage_alias]
pub type Services = StorageMap<MockStaking, Blake2_128Concat, (NetUid, AccountId), ()>;
/// The gamma spent for each payer, as the subtensor pallet would keep it.
#[storage_alias]
pub type Spent = StorageMap<
    MockStaking,
    Blake2_128Concat,
    (NetUid, AccountId, Payer<AccountId>),
    u64,
    frame_support::pallet_prelude::ValueQuery,
>;
/// The validators that are registered on root, with their uids there.
#[storage_alias]
pub type RootValidators = StorageMap<MockStaking, Blake2_128Concat, AccountId, u16>;
/// The names in the on-chain identities of validators. One without a name here is
/// called "Validator".
#[storage_alias]
pub type IdentityNames = StorageMap<MockStaking, Blake2_128Concat, AccountId, Vec<u8>>;
/// The TAO that each vault has staked on root at each validator.
#[storage_alias]
pub type RootStaked = StorageMap<
    MockStaking,
    Blake2_128Concat,
    (AccountId, AccountId),
    u64,
    frame_support::pallet_prelude::ValueQuery,
>;
/// What each vault's stake has earned at each validator and has not claimed.
#[storage_alias]
pub type RootEarned = StorageMap<
    MockStaking,
    Blake2_128Concat,
    (AccountId, AccountId),
    u64,
    frame_support::pallet_prelude::ValueQuery,
>;
/// What a stake on root loses, in parts of a million. Root loses nothing; a test sets
/// this to see that a rebalance holds its limit.
#[storage_alias]
pub type RootStakeLoss = StorageValue<MockStaking, u32, frame_support::pallet_prelude::ValueQuery>;

/// The rao that an unstake on root frees less than it was asked for, and leaves staked: as
/// when the staking pallet's share arithmetic rounds a position down.
#[frame_support::storage_alias]
pub type RootUnstakeRounding =
    StorageValue<MockStaking, u64, frame_support::pallet_prelude::ValueQuery>;

/// The validators at which a claim fails.
#[storage_alias]
pub type RootClaimFails = StorageMap<MockStaking, Blake2_128Concat, AccountId, ()>;

/// The validators at which a claim uses up what was earned and pays nothing for it: the
/// validator's fund holds only what no pool can buy.
#[storage_alias]
pub type RootClaimPaysNothing = StorageMap<MockStaking, Blake2_128Concat, AccountId, ()>;

/// How many hotkeys each account stakes at, for the weight of its unstakes. The mock
/// does not keep the list itself: a test sets its length.
#[storage_alias]
pub type StakingHotkeys = StorageMap<
    MockStaking,
    Blake2_128Concat,
    AccountId,
    u32,
    frame_support::pallet_prelude::ValueQuery,
>;

/// The payments the mock staking saw: payer, chain and nonce.
#[storage_alias]
pub type Payments = StorageValue<
    MockStaking,
    Vec<(Payer<AccountId>, OriginChain, u64)>,
    frame_support::pallet_prelude::ValueQuery,
>;

#[derive_impl(pallet_balances::config_preludes::TestDefaultConfig)]
impl pallet_balances::Config for Test {
    type AccountStore = System;
    type Balance = TaoBalance;
    type ExistentialDeposit = ExistentialDeposit;
}

#[derive_impl(pallet_timestamp::config_preludes::TestDefaultConfig)]
impl pallet_timestamp::Config for Test {}

pub type Pauser = EitherOfDiverse<EnsureRoot<AccountId>, EnsureGuardian<Test>>;

impl pallet_tusd::Config for Test {
    type AdminOrigin = EnsureRoot<AccountId>;
    type PauseOrigin = Pauser;
    type MinBalance = MinBalance;
    type WeightInfo = ();
}

/// Whether the oracle has no fresh price. Tests set it; the oracle has one otherwise.
#[storage_alias]
pub type OracleStale = StorageValue<MockOracle, bool, frame_support::pallet_prelude::ValueQuery>;

/// What the dissolution of a subnet paid the alpha vault: [`pay_out_dissolved`].
#[storage_alias]
pub type DissolvedTao = StorageMap<
    MockOracle,
    frame_support::Identity,
    NetUid,
    TaoBalance,
    frame_support::pallet_prelude::ValueQuery,
>;

pub struct MockOracle;
impl pallet_liquidity_book::TaoUsdOracle for MockOracle {
    fn tao_usd_price() -> Option<u64> {
        (!OracleStale::get()).then_some(ORACLE_PRICE)
    }
}

impl pallet_liquidity_book::Config for Test {
    type Currency = Balances;
    type AdminOrigin = EnsureRoot<AccountId>;
    type PauseOrigin = Pauser;
    type PriceOracle = MockOracle;
    type PalletId = PoolPalletId;
    type BinStep = BinStep;
    type MaxBinsPerSwap = MaxBinsPerSwap;
    type MaxBins = MaxBins;
    type MaxBinsPerCall = MaxBinsPerCall;
    type TwapPeriod = TwapPeriod;
    type WeightInfo = ();
}

/// The bins that the rails tests' pool spreads each side over.
pub const POOL_BINS: u32 = 200;

/// `provider` opens the pool at the oracle's price: `tao` spread evenly over the
/// [`POOL_BINS`] bins above the price and `tusd` over as many below it.
pub fn seed_pool(provider: AccountId, tao: u64, tusd: u64) {
    let active = pallet_liquidity_book::math::id_of(
        pallet_liquidity_book::math::to_internal(ORACLE_PRICE).unwrap(),
        BinStep::get(),
    )
    .unwrap();
    // One call for each side: a call names at most 256 bins.
    let above: Vec<_> = (1..=POOL_BINS)
        .map(|i| pallet_liquidity_book::BinDeposit {
            id: active + i,
            tao: (tao / u64::from(POOL_BINS)).into(),
            tusd: 0.into(),
        })
        .collect();
    let below: Vec<_> = (1..=POOL_BINS)
        .map(|i| pallet_liquidity_book::BinDeposit {
            id: active - i,
            tao: 0.into(),
            tusd: (tusd / u64::from(POOL_BINS)).into(),
        })
        .collect();
    for bins in [above, below] {
        assert_ok!(Pool::add_liquidity(
            RuntimeOrigin::signed(provider.clone()),
            bins.try_into().unwrap(),
            active,
            0
        ));
    }
}

/// `seller` sells TAO into the pool, in swaps of 100 TAO a block, until the pool prices
/// TAO a fifth below the oracle. One block for each swap: the pool's window, a block long,
/// follows the tUSD that is left, and one block would not hold all the swaps.
pub fn push_price_a_fifth_down(seller: AccountId) {
    fund_tao(seller.clone(), 10_000 * UNIT);
    while Pool::spot_price().unwrap() > ORACLE_PRICE * 4 / 5 {
        assert_ok!(Pool::swap_tao_for_tusd(
            RuntimeOrigin::signed(seller.clone()),
            (100 * UNIT).into(),
            0.into()
        ));
        System::set_block_number(System::block_number() + 1);
    }
}

/// Staking without a subnet AMM: every subnet pays [`ALPHA_PER_TAO`] alpha for a TAO, both
/// ways, and holds the TAO at [`SUBNET_POOL`]. Tests add emissions with [`accrue`].
///
/// Like the subtensor pallet, it leaves the existential deposit in the account that pays.
pub struct MockStaking;

impl MockStaking {
    fn live(netuid: NetUid) -> Result<(), DispatchError> {
        match Self::subnet_status(netuid) {
            SubnetStatus::Live { .. } => Ok(()),
            _ => Err(NOT_LIVE),
        }
    }

    /// Moves `tao` of `payer`'s into the subnet, less what keeps the payer's account alive.
    /// Returns what moved.
    fn pay_in(payer: &AccountId, tao: TaoBalance) -> Result<TaoBalance, DispatchError> {
        Self::pay_in_to(payer, &SUBNET_POOL, tao)
    }

    /// Moves `tao` of `payer`'s to `pool`, less what keeps the payer's account alive.
    /// Returns what moved.
    fn pay_in_to(
        payer: &AccountId,
        pool: &AccountId,
        tao: TaoBalance,
    ) -> Result<TaoBalance, DispatchError> {
        let tao = tao.min(Balances::reducible_balance(
            payer,
            Preservation::Preserve,
            Fortitude::Polite,
        ));
        if tao == TaoBalance::from(0) {
            return Err(DispatchError::Token(TokenError::FundsUnavailable));
        }
        Balances::transfer(payer, pool, tao, Preservation::Preserve)?;
        Ok(tao)
    }
}

impl RailsStaking<AccountId> for MockStaking {
    fn subnet_status(netuid: NetUid) -> SubnetStatus {
        match Subnets::get(netuid) {
            Some((0, generation, _)) => SubnetStatus::Live { generation },
            Some((1, ..)) => SubnetStatus::Dissolving,
            _ => SubnetStatus::Absent,
        }
    }

    fn subnet_name(netuid: NetUid) -> Option<Vec<u8>> {
        Subnets::get(netuid)
            .map(|(.., name)| name)
            .filter(|name| !name.is_empty())
    }

    fn subnet_registered_at(netuid: NetUid) -> u64 {
        RegisteredAt::get(netuid).unwrap_or_default()
    }

    fn pool_reserves(netuid: NetUid) -> (TaoBalance, AlphaBalance) {
        let (tao, alpha) = Pools::get(netuid).unwrap_or(DEEP_POOL);
        (TaoBalance::from(tao), AlphaBalance::from(alpha))
    }

    fn netuid_bound() -> u16 {
        NETUID_BOUND
    }

    fn open_index(netuid: NetUid, vault: &AccountId) -> Result<(), DispatchError> {
        Self::live(netuid)?;
        OpenedIndexes::insert(netuid, vault);
        Ok(())
    }

    fn identity_name(hotkey: &AccountId) -> Option<Vec<u8>> {
        IdentityNames::get(hotkey)
            .or_else(|| RootValidators::contains_key(hotkey).then(|| b"Validator".to_vec()))
    }

    fn open_tao_index(vault: &AccountId) -> Result<(), DispatchError> {
        TaoIndexOwner::put(vault);
        Ok(())
    }

    fn staked(vault: &AccountId, netuid: NetUid) -> AlphaBalance {
        Staked::get((vault.clone(), netuid)).into()
    }

    fn stake(
        vault: &AccountId,
        netuid: NetUid,
        tao: TaoBalance,
    ) -> Result<AlphaBalance, DispatchError> {
        Self::live(netuid)?;
        let tao = Self::pay_in(vault, tao)?;
        let alpha = u64::from(tao) * ALPHA_PER_TAO;
        Staked::mutate((vault.clone(), netuid), |staked| *staked += alpha);
        Ok(alpha.into())
    }

    fn unstake(
        vault: &AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
    ) -> Result<TaoBalance, DispatchError> {
        Self::live(netuid)?;
        let alpha = u64::from(alpha);
        let left = Staked::get((vault.clone(), netuid))
            .checked_sub(alpha)
            .ok_or(DispatchError::Token(
                sp_runtime::TokenError::FundsUnavailable,
            ))?;
        let tao = TaoBalance::from(alpha / ALPHA_PER_TAO);
        Balances::transfer(&SUBNET_POOL, vault, tao, Preservation::Expendable)?;
        Staked::insert((vault.clone(), netuid), left);
        Ok(tao)
    }

    fn spend_at_service(
        funder: &AccountId,
        netuid: NetUid,
        service: &AccountId,
        tao: TaoBalance,
        tao_usd_price_cap: u64,
        payment: BridgedPayment<AccountId>,
    ) -> Result<(AlphaBalance, GammaBalance), DispatchError> {
        Self::live(netuid)?;
        if !Services::contains_key((netuid, service.clone())) {
            return Err(NO_SERVICE);
        }
        let tao = Self::pay_in(funder, tao)?;
        let price = u128::from(ORACLE_PRICE.min(tao_usd_price_cap));
        let gamma = (u128::from(u64::from(tao)) * price / u128::from(UNIT)) as u64;
        Spent::mutate((netuid, service.clone(), payment.payer.clone()), |spent| {
            *spent += gamma
        });
        Payments::append((payment.payer, payment.origin_chain, payment.origin_nonce));
        Ok(((u64::from(tao) * ALPHA_PER_TAO).into(), gamma.into()))
    }

    fn open_index_weight() -> Weight {
        Weight::from_parts(1_000, 0)
    }

    fn is_root_validator(validator: &AccountId) -> bool {
        RootValidators::contains_key(validator)
    }

    fn root_validators() -> Vec<(u16, AccountId)> {
        RootValidators::iter()
            .map(|(validator, uid)| (uid, validator))
            .collect()
    }

    fn root_validators_weight() -> Weight {
        Weight::from_parts(1_000, 0)
    }

    fn root_staked(vault: &AccountId, validator: &AccountId) -> TaoBalance {
        RootStaked::get((vault.clone(), validator.clone())).into()
    }

    fn min_root_stake() -> TaoBalance {
        MIN_ROOT_STAKE.into()
    }

    fn stake_root(
        vault: &AccountId,
        validator: &AccountId,
        tao: TaoBalance,
    ) -> Result<TaoBalance, DispatchError> {
        if u64::from(tao) < MIN_ROOT_STAKE {
            return Err(TOO_LITTLE);
        }
        // The staking pallet lets the list of a basket's account grow no further than its
        // cap. The mock keeps only the length that a test set.
        let position = (vault.clone(), validator.clone());
        if RootStaked::get(&position) == 0
            && u64::from(StakingHotkeys::get(vault)) >= MOST_STAKING_HOTKEYS
        {
            return Err(TOO_MANY);
        }
        let tao = Self::pay_in_to(vault, &ROOT_POOL, tao)?;
        let staked = u64::from(tao) - Permill::from_parts(RootStakeLoss::get()) * u64::from(tao);
        RootStaked::mutate(position, |stake| *stake += staked);
        Ok(staked.into())
    }

    fn unstake_root(
        vault: &AccountId,
        validator: &AccountId,
        tao: TaoBalance,
    ) -> Result<TaoBalance, DispatchError> {
        let key = (vault.clone(), validator.clone());
        let left = RootStaked::get(&key)
            .checked_sub(u64::from(tao))
            .ok_or(DispatchError::Token(TokenError::FundsUnavailable))?;
        // Less than the least moves only if it is all that is staked there.
        if u64::from(tao) < MIN_ROOT_STAKE && left != 0 {
            return Err(TOO_LITTLE);
        }
        // Rounding frees a little less than was asked for, and leaves it staked.
        let short = RootUnstakeRounding::get().min(u64::from(tao));
        let (tao, left) = (TaoBalance::from(u64::from(tao) - short), left + short);
        // A nomination that would be too small leaves with what was asked for.
        let (paid, left) = if left < MIN_ROOT_NOMINATION {
            ((u64::from(tao) + left).into(), 0)
        } else {
            (tao, left)
        };
        Balances::transfer(&ROOT_POOL, vault, paid, Preservation::Expendable)?;
        RootStaked::insert(key, left);
        Ok(paid)
    }

    fn claim_root(
        vault: &AccountId,
        validator: &AccountId,
    ) -> Result<RootClaim, (DispatchError, Weight)> {
        let key = (vault.clone(), validator.clone());
        // A claim that fails has done a part of its work by then, and undone none of it:
        // the hub must roll it back.
        let earned = RootEarned::take(&key);
        if RootClaimFails::contains_key(validator) {
            return Err((CLAIM_FAILS, Weight::from_parts(CLAIM_WEIGHT / 2, 0)));
        }
        if !RootClaimPaysNothing::contains_key(validator) {
            RootStaked::mutate(key, |stake| *stake += earned);
        }
        Ok(RootClaim {
            weight: Self::claim_root_weight(validator),
            used_up: earned != 0,
        })
    }

    fn claim_root_weight(_validator: &AccountId) -> Weight {
        Weight::from_parts(CLAIM_WEIGHT, 0)
    }

    fn take_dissolved_tao(netuid: NetUid) -> TaoBalance {
        DissolvedTao::take(netuid)
    }

    fn is_unused(account: &AccountId) -> bool {
        StakingHotkeys::get(account) == 0
    }

    fn unstake_walk_bound() -> Weight {
        Weight::from_parts(WALK_WEIGHT_PER_HOTKEY * MOST_STAKING_HOTKEYS, 0)
    }

    fn unstake_walk_weight(vault: &AccountId, more: u32) -> Weight {
        let entries = u64::from(StakingHotkeys::get(vault));
        let grown = (entries + u64::from(more))
            .min(MOST_STAKING_HOTKEYS)
            .max(entries);
        Weight::from_parts(WALK_WEIGHT_PER_HOTKEY * grown, 0)
    }

    fn root_leg_weight() -> Weight {
        Weight::from_parts(ROOT_LEG_WEIGHT, 0)
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn benchmark_subnet(index: u16) -> NetUid {
        add_subnet(index + 1, "Benchmark");
        NetUid::from(index + 1)
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn benchmark_service(netuid: NetUid) -> AccountId {
        let service = account(79);
        add_service(netuid.into(), service.clone());
        service
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn benchmark_root_validator(index: u16) -> AccountId {
        let validator = account(100 + index as u8);
        add_root_validator(validator.clone());
        validator
    }
}

impl<C> frame_system::offchain::CreateTransactionBase<C> for Test
where
    RuntimeCall: From<C>,
{
    type Extrinsic = UncheckedExtrinsic;
    type RuntimeCall = RuntimeCall;
}

impl<C> frame_system::offchain::CreateBare<C> for Test
where
    RuntimeCall: From<C>,
{
    fn create_bare(call: RuntimeCall) -> UncheckedExtrinsic {
        UncheckedExtrinsic::new_bare(call)
    }
}

pub type UncheckedExtrinsic = frame_system::mocking::MockUncheckedExtrinsic<Test>;

/// The bridge key of validator `index`.
pub fn validator_key(index: u8) -> libsecp256k1::SecretKey {
    libsecp256k1::SecretKey::parse(&[index.saturating_add(1); 32]).expect("a valid key")
}

/// The Ethereum address of the bridge key of validator `index`.
pub fn validator(index: u8) -> H160 {
    let public = libsecp256k1::PublicKey::from_secret_key(&validator_key(index)).serialize();
    crate::transport::address_of_uncompressed(public[1..].try_into().unwrap())
}

/// What validator `index` signs over `digest`: r, s and v of 27 or 28.
pub fn sign_as(index: u8, digest: &[u8; 32]) -> [u8; 65] {
    let (signature, recovery) =
        libsecp256k1::sign(&libsecp256k1::Message::parse(digest), &validator_key(index));
    let mut bytes = [0u8; 65];
    bytes[..64].copy_from_slice(&signature.serialize());
    bytes[64] = recovery.serialize() + 27;
    bytes
}

impl crate::Config for Test {
    type Staking = MockStaking;
    type Time = Timestamp;
    type AdminOrigin = EnsureRoot<AccountId>;
    type PauseOrigin = Pauser;
    type PalletId = RailsPalletId;
    type MaxOutbox = MaxOutbox;
    type HubDomain = HubDomain;
    type MaxAttestationsPerBlock = MaxAttestationsPerBlock;
    type ReceiptsKept = ReceiptsKept;
    type LimitPeriod = LimitPeriod;
    type BasketPeriod = BasketPeriod;
    type MinHarvest = MinHarvest;
    type DefaultTusdFee = DefaultTusdFee;
    type WeightInfo = ();
}

/// Adds a live subnet that published `name`.
pub fn add_subnet(netuid: u16, name: &str) {
    Subnets::insert(NetUid::from(netuid), (0, 1, name.as_bytes().to_vec()));
}

pub fn set_subnet_status(netuid: u16, status: SubnetStatus) {
    Subnets::mutate(NetUid::from(netuid), |subnet| {
        let name = subnet.take().map(|(.., name)| name).unwrap_or_default();
        *subnet = match status {
            SubnetStatus::Live { generation } => Some((0, generation, name)),
            SubnetStatus::Dissolving => Some((1, 0, name)),
            SubnetStatus::Absent => None,
        };
    });
}

/// Lets `service` take credits on `netuid`.
pub fn add_service(netuid: u16, service: AccountId) {
    Services::insert((NetUid::from(netuid), service), ());
}

/// Registers `validator` on root, at the next uid. Registering it again changes nothing.
pub fn add_root_validator(validator: AccountId) {
    if RootValidators::contains_key(&validator) {
        return;
    }
    let uid = RootValidators::iter_values().max().map_or(0, |uid| uid + 1);
    RootValidators::insert(validator, uid);
}

/// Registers `validator` on root at `uid`, in the place of whoever held it.
pub fn register_root_validator_at(uid: u16, validator: AccountId) {
    let held: Vec<AccountId> = RootValidators::iter()
        .filter(|(_, at)| *at == uid)
        .map(|(holder, _)| holder)
        .collect();
    for holder in held {
        RootValidators::remove(holder);
    }
    RootValidators::insert(validator, uid);
}

/// Takes `validator` off root. The stake at it stays where it is.
pub fn deregister_root_validator(validator: AccountId) {
    RootValidators::remove(validator);
}

/// A validator swaps its hotkey: all that `basket` has staked at `from` is at `to` now,
/// and if `from` is registered on root, `to` takes its uid there.
pub fn swap_root_hotkey(basket: u16, from: AccountId, to: AccountId) {
    let vault = Rails::basket_account(basket);
    let stake = RootStaked::take((vault.clone(), from.clone()));
    RootStaked::mutate((vault, to.clone()), |staked| *staked += stake);
    if let Some(uid) = RootValidators::take(from) {
        RootValidators::insert(to, uid);
    }
}

/// The staking pallet's rounding: the position of `basket` at `validator` reads `rao`
/// lower. The TAO stays in the pool: it is other stakers' now.
pub fn round_root_stake_down(basket: u16, validator: AccountId, rao: u64) {
    RootStaked::mutate((Rails::basket_account(basket), validator), |staked| {
        *staked -= rao
    });
}

/// Someone transfers `tao` of stake on root at `validator` to the account of `basket`.
/// The TAO behind it exists.
pub fn give_root_stake(basket: u16, validator: AccountId, tao: u64) {
    RootStaked::mutate((Rails::basket_account(basket), validator), |staked| {
        *staked += tao
    });
    fund_tao(ROOT_POOL, tao);
}

/// Root dividends: the stake of `basket` at `validator` earns `tao`, which a claim stakes
/// there. The TAO to pay it out exists.
pub fn accrue_root(basket: u16, validator: AccountId, tao: u64) {
    RootEarned::mutate((Rails::basket_account(basket), validator), |earned| {
        *earned += tao
    });
    fund_tao(ROOT_POOL, tao);
}

/// Emissions: the vault of `netuid` earns `alpha`, and the TAO to pay it out exists.
pub fn accrue(netuid: u16, alpha: u64) {
    let vault = Rails::alpha_vault();
    Staked::mutate((vault, NetUid::from(netuid)), |staked| *staked += alpha);
    fund_tao(SUBNET_POOL, alpha / ALPHA_PER_TAO);
}

/// The dissolution of `netuid` pays the alpha vault `tao` for its stake there, and the
/// staking pallet counts it for the subnet.
pub fn pay_out_dissolved(netuid: u16, tao: u64) {
    Staked::remove((Rails::alpha_vault(), NetUid::from(netuid)));
    fund_tao(Rails::alpha_vault(), tao);
    DissolvedTao::mutate(NetUid::from(netuid), |paid| *paid += TaoBalance::from(tao));
}

pub fn fund_tao(who: AccountId, tao: u64) {
    let held = Balances::free_balance(&who);
    Balances::set_balance(&who, held + TaoBalance::from(tao));
}

pub fn fund_tusd(who: AccountId, tusd: u64) {
    assert_ok!(Tusd::mint(FAUCET, &who, tusd.into()));
}

/// Registers and enables a bridge whose own cap and mint window no test reaches.
pub fn open_bridge(id: u32, origin: OriginChain) {
    assert_ok!(Tusd::set_bridge(
        RuntimeOrigin::root(),
        id,
        pallet_tusd::BridgeRoute {
            origin,
            domain: id,
            portal: portal(id),
            asset: StableAsset::Usdc,
        },
        TusdBalance::from(u64::MAX / 4),
        TusdBalance::from(u64::MAX / 4),
        1,
    ));
    assert_ok!(Tusd::set_bridge_enabled(RuntimeOrigin::root(), id, true));
}

/// A chain with the rails ready: bridges to Base and Ethereum, started, one bridge validator
/// and a guardian, a
/// pool of 10,000 TAO and 4,000,000 tUSD whose time-weighted price is established, and
/// canonical TAO registered on Base.
pub fn new_test_ext() -> sp_io::TestExternalities {
    let storage = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .expect("frame_system storage should build");
    let mut ext = sp_io::TestExternalities::new(storage);
    ext.execute_with(|| {
        System::set_block_number(1);
        Timestamp::set_timestamp(1_000_000);
        open_bridge(BASE, BASE_CHAIN);
        open_bridge(ETHEREUM, ETHEREUM_CHAIN);
        open_bridge(FAUCET, OriginChain::Bittensor);
        // Before the hub serves a bridge, a change of the limits queues no message.
        for chain in [BASE_CHAIN, ETHEREUM_CHAIN] {
            assert_ok!(Rails::set_bridge_limits(
                RuntimeOrigin::root(),
                chain,
                WIDE_LIMITS
            ));
        }
        // The hub serves both bridges: they share their chains' limits.
        for (bridge, chain) in [(BASE, BASE_CHAIN), (ETHEREUM, ETHEREUM_CHAIN)] {
            assert_ok!(Rails::serve(bridge, chain));
            assert_ok!(Rails::set_max_order_slots(RuntimeOrigin::root(), bridge, 0));
        }
        // One bridge validator, whose word is enough. No portal learns of it: a portal
        // gets its first set when it is deployed.
        assert_ok!(Rails::add_bridge_authority(
            RuntimeOrigin::root(),
            validator(0)
        ));
        assert_ok!(Rails::set_guardian(RuntimeOrigin::root(), Some(GUARDIAN)));

        assert_ok!(Pool::set_enabled(RuntimeOrigin::root(), true));
        assert_ok!(Pool::set_swap_caps(
            RuntimeOrigin::root(),
            pallet_liquidity_book::SwapCaps {
                per_swap: Permill::from_percent(50),
                per_window: Permill::one(),
                window: 1,
            }
        ));
        fund_tao(PROVIDER, 10_001 * UNIT);
        fund_tusd(PROVIDER, 4_000_000 * UNIT);
        seed_pool(PROVIDER, 10_000 * UNIT, 4_000_000 * UNIT);
        System::set_block_number(1 + u64::from(TWAP_PERIOD));

        assert_ok!(Rails::register_token(
            RuntimeOrigin::root(),
            BASE,
            crate::SpokeAsset::Tao,
            H160::repeat_byte(0x7A)
        ));
        assert_ok!(Rails::set_tao_cap(
            RuntimeOrigin::root(),
            BASE,
            (1_000 * UNIT).into()
        ));
        fund_tao(SUBNET_POOL, UNIT);
        // The tests of the markets that the hub opens itself turn the rules on.
        crate::MarketRulesOf::<Test>::put(crate::MarketRules {
            automatic: false,
            ..Default::default()
        });
    });
    ext
}
