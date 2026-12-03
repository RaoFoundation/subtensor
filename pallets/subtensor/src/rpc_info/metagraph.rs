use super::*;
extern crate alloc;
use crate::epoch::math::*;
use codec::Compact;
use frame_support::IterableStorageDoubleMap;
use frame_support::pallet_prelude::{Decode, Encode};
use pallet_commitments::GetCommitments;
use sp_runtime::PerU16;
use substrate_fixed::types::I64F64;
use substrate_fixed::types::I96F32;
use subtensor_macros::freeze_struct;
use subtensor_runtime_common::{AlphaBalance, MechId, NetUid, NetUidStorageIndex, TaoBalance};

#[freeze_struct("93460b9b3cbf6d4e")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct Metagraph<AccountId: TypeInfo + Encode + Decode> {
    // Subnet index
    netuid: Compact<NetUid>,

    // Name and symbol
    name: Vec<Compact<u8>>,              // name
    symbol: Vec<Compact<u8>>,            // token symbol
    identity: Option<SubnetIdentityV3>,  // identity information.
    network_registered_at: Compact<u64>, // block at registration

    // Keys for owner.
    owner_hotkey: AccountId,  // hotkey
    owner_coldkey: AccountId, // coldkey.

    // Tempo terms.
    block: Compact<u64>,                  // block at call.
    tempo: Compact<u16>,                  // epoch tempo
    last_step: Compact<u64>,              // last epoch
    blocks_since_last_step: Compact<u64>, // blocks since last epoch.

    // Subnet emission terms
    subnet_emission: Compact<u64>,    // subnet emission via stao
    alpha_in: Compact<AlphaBalance>,  // amount of alpha in reserve
    alpha_out: Compact<AlphaBalance>, // amount of alpha outstanding
    tao_in: Compact<TaoBalance>,      // amount of tao injected per block
    alpha_out_emission: Compact<AlphaBalance>, // amount injected in alpha reserves per block
    alpha_in_emission: Compact<AlphaBalance>, // amount injected outstanding per block
    tao_in_emission: Compact<TaoBalance>, // amount of tao injected per block
    pending_alpha_emission: Compact<AlphaBalance>, // pending alpha to be distributed
    pending_root_emission: Compact<TaoBalance>, // pending tao for root divs to be distributed
    subnet_volume: Compact<u128>,     // volume of the subnet in TAO
    moving_price: I96F32,             // subnet moving price.

    // Hparams for epoch
    rho: Compact<u16>,   // subnet rho param
    kappa: Compact<u16>, // subnet kappa param

    // Validator params
    min_allowed_weights: Compact<u16>, // min allowed weights per val
    max_weights_limit: Compact<u16>,   // max allowed weights per val
    weights_version: Compact<u64>,     // allowed weights version
    weights_rate_limit: Compact<u64>,  // rate limit on weights
    activity_cutoff: Compact<u64>,     // validator weights cut off period in blocks
    max_validators: Compact<u16>,      // max allowed validators

    // Registration
    num_uids: Compact<u16>,
    max_uids: Compact<u16>,
    burn: Compact<TaoBalance>,              // current burn cost
    difficulty: Compact<u64>,               // current difficulty
    registration_allowed: bool,             // allows registrations
    pow_registration_allowed: bool,         // pow registration enabled
    immunity_period: Compact<u16>,          // subnet miner immunity period
    min_difficulty: Compact<u64>,           // min pow difficulty
    max_difficulty: Compact<u64>,           // max pow difficulty
    min_burn: Compact<TaoBalance>,          // min tao burn
    max_burn: Compact<TaoBalance>,          // max tao burn
    adjustment_alpha: Compact<u64>,         // adjustment speed for registration params
    adjustment_interval: Compact<u16>,      // pow and burn adjustment interval
    target_regs_per_interval: Compact<u16>, // target registrations per interval
    max_regs_per_block: Compact<u16>,       // max registrations per block
    serving_rate_limit: Compact<u64>,       // axon serving rate limit

    // CR
    commit_reveal_weights_enabled: bool, // Is CR enabled
    commit_reveal_period: Compact<u64>,  // Commit reveal interval

    // Bonds
    liquid_alpha_enabled: bool,     // Bonds liquid enabled
    alpha_high: Compact<u16>,       // Alpha param high
    alpha_low: Compact<u16>,        // Alpha param low
    bonds_moving_avg: Compact<u64>, // Bonds moving avg

    // Metagraph info.
    hotkeys: Vec<AccountId>,                    // hotkey per UID
    coldkeys: Vec<AccountId>,                   // coldkey per UID
    identities: Vec<Option<ChainIdentityOfV2>>, // coldkeys identities
    axons: Vec<AxonInfo>,                       // UID axons
    active: Vec<bool>,                          // Avtive per UID
    validator_permit: Vec<bool>,                // Val permit per UID
    pruning_score: Vec<Compact<u16>>,           // Pruning per UID
    last_update: Vec<Compact<u64>>,             // Last update per UID
    emission: Vec<Compact<AlphaBalance>>,       // Emission per UID
    dividends: Vec<Compact<PerU16>>,            // Dividends per UID
    incentives: Vec<Compact<PerU16>>,           // Mining incentives per UID
    consensus: Vec<Compact<PerU16>>,            // Consensus per UID
    trust: Vec<Compact<PerU16>>,                // Trust per UID
    rank: Vec<Compact<u16>>,                    // Rank per UID
    block_at_registration: Vec<Compact<u64>>,   // Reg block per UID
    alpha_stake: Vec<Compact<AlphaBalance>>,    // Alpha staked per UID
    tao_stake: Vec<Compact<TaoBalance>>,        // TAO staked per UID
    total_stake: Vec<Compact<TaoBalance>>,      // Total stake per UID

    // Dividend break down.
    tao_dividends_per_hotkey: Vec<(AccountId, Compact<TaoBalance>)>, // List of dividend payouts in tao via root.
    alpha_dividends_per_hotkey: Vec<(AccountId, Compact<AlphaBalance>)>, // List of dividend payout in alpha via subnet.

    // Miner collateral (per UID; zero when the hotkey has no collateral entry).
    collateral_locked: Vec<Compact<AlphaBalance>>, // Locked collateral per UID
    collateral_min: Vec<Compact<AlphaBalance>>,    // Miner-set collateral floor per UID
    collateral_earned: Vec<Compact<AlphaBalance>>, // Lifetime emission earned per UID (since collateral existed)
}

#[freeze_struct("bb7420226d39c0eb")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct SelectiveMetagraph<AccountId: TypeInfo + Encode + Decode + Clone> {
    // Subnet index
    netuid: Compact<NetUid>,

    // Name and symbol
    name: Option<Vec<Compact<u8>>>,              // name
    symbol: Option<Vec<Compact<u8>>>,            // token symbol
    identity: Option<Option<SubnetIdentityV3>>,  // identity information
    network_registered_at: Option<Compact<u64>>, // block at registration

    // Keys for owner.
    owner_hotkey: Option<AccountId>,  // hotkey
    owner_coldkey: Option<AccountId>, // coldkey

    // Tempo terms
    block: Option<Compact<u64>>,                  // block at call
    tempo: Option<Compact<u16>>,                  // epoch tempo
    last_step: Option<Compact<u64>>,              // last epoch
    blocks_since_last_step: Option<Compact<u64>>, // blocks since last epoch

    // Subnet emission terms
    subnet_emission: Option<Compact<u64>>, // subnet emission via stao
    alpha_in: Option<Compact<AlphaBalance>>, // amount of alpha in reserve
    alpha_out: Option<Compact<AlphaBalance>>, // amount of alpha outstanding
    tao_in: Option<Compact<TaoBalance>>,   // amount of tao injected per block
    alpha_out_emission: Option<Compact<AlphaBalance>>, // amount injected in alpha reserves per block
    alpha_in_emission: Option<Compact<AlphaBalance>>,  // amount injected outstanding per block
    tao_in_emission: Option<Compact<TaoBalance>>,      // amount of tao injected per block
    pending_alpha_emission: Option<Compact<AlphaBalance>>, // pending alpha to be distributed
    pending_root_emission: Option<Compact<TaoBalance>>, // panding tao for root divs to be distributed
    subnet_volume: Option<Compact<u128>>,               // volume of the subnet in TAO
    moving_price: Option<I96F32>,                       // subnet moving price.

    // Hparams for epoch
    rho: Option<Compact<u16>>,   // subnet rho param
    kappa: Option<Compact<u16>>, // subnet kappa param

    // Validator params
    min_allowed_weights: Option<Compact<u16>>, // min allowed weights per val
    max_weights_limit: Option<Compact<u16>>,   // max allowed weights per val
    weights_version: Option<Compact<u64>>,     // allowed weights version
    weights_rate_limit: Option<Compact<u64>>,  // rate limit on weights
    activity_cutoff: Option<Compact<u64>>, // validator weights cut off period in blocks (effective = factor × tempo / 1000)
    max_validators: Option<Compact<u16>>,  // max allowed validators

    // Registration
    num_uids: Option<Compact<u16>>,
    max_uids: Option<Compact<u16>>,
    burn: Option<Compact<TaoBalance>>,         // current burn cost
    difficulty: Option<Compact<u64>>,          // current difficulty
    registration_allowed: Option<bool>,        // allows registrations
    pow_registration_allowed: Option<bool>,    // pow registration enabled
    immunity_period: Option<Compact<u16>>,     // subnet miner immunity period
    min_difficulty: Option<Compact<u64>>,      // min pow difficulty
    max_difficulty: Option<Compact<u64>>,      // max pow difficulty
    min_burn: Option<Compact<TaoBalance>>,     // min tao burn
    max_burn: Option<Compact<TaoBalance>>,     // max tao burn
    adjustment_alpha: Option<Compact<u64>>,    // adjustment speed for registration params
    adjustment_interval: Option<Compact<u16>>, // pow and burn adjustment interval
    target_regs_per_interval: Option<Compact<u16>>, // target registrations per interval
    max_regs_per_block: Option<Compact<u16>>,  // max registrations per block
    serving_rate_limit: Option<Compact<u64>>,  // axon serving rate limit

    // CR
    commit_reveal_weights_enabled: Option<bool>, // Is CR enabled
    commit_reveal_period: Option<Compact<u64>>,  // Commit reveal interval

    // Bonds
    liquid_alpha_enabled: Option<bool>,     // Bonds liquid enabled
    alpha_high: Option<Compact<u16>>,       // Alpha param high
    alpha_low: Option<Compact<u16>>,        // Alpha param low
    bonds_moving_avg: Option<Compact<u64>>, // Bonds moving avg

    // Metagraph info.
    hotkeys: Option<Vec<AccountId>>,  // hotkey per UID
    coldkeys: Option<Vec<AccountId>>, // coldkey per UID
    identities: Option<Vec<Option<ChainIdentityOfV2>>>, // coldkeys identities
    axons: Option<Vec<AxonInfo>>,     // UID axons.
    active: Option<Vec<bool>>,        // Avtive per UID
    validator_permit: Option<Vec<bool>>, // Val permit per UID
    pruning_score: Option<Vec<Compact<u16>>>, // Pruning per UID
    last_update: Option<Vec<Compact<u64>>>, // Last update per UID
    emission: Option<Vec<Compact<AlphaBalance>>>, // Emission per UID
    dividends: Option<Vec<Compact<PerU16>>>, // Dividends per UID
    incentives: Option<Vec<Compact<PerU16>>>, // Mining incentives per UID
    consensus: Option<Vec<Compact<PerU16>>>, // Consensus per UID
    trust: Option<Vec<Compact<PerU16>>>, // Trust per UID
    rank: Option<Vec<Compact<u16>>>,  // Rank per UID
    block_at_registration: Option<Vec<Compact<u64>>>, // Reg block per UID
    alpha_stake: Option<Vec<Compact<AlphaBalance>>>, // Alpha staked per UID
    tao_stake: Option<Vec<Compact<TaoBalance>>>, // TAO staked per UID
    total_stake: Option<Vec<Compact<TaoBalance>>>, // Total stake per UID

    // Dividend break down.
    tao_dividends_per_hotkey: Option<Vec<(AccountId, Compact<TaoBalance>)>>, // List of dividend payouts in tao via root
    alpha_dividends_per_hotkey: Option<Vec<(AccountId, Compact<AlphaBalance>)>>, // List of dividend payout in alpha via subnet

    // validators
    validators: Option<Vec<Compact<u16>>>, // List of validators
    // commitments
    commitments: Option<Vec<(AccountId, Vec<Compact<u8>>)>>, // List of commitments

    // Miner collateral (per UID; zero when the hotkey has no collateral entry).
    collateral_locked: Option<Vec<Compact<AlphaBalance>>>, // Locked collateral per UID
    collateral_min: Option<Vec<Compact<AlphaBalance>>>,    // Miner-set collateral floor per UID
    collateral_earned: Option<Vec<Compact<AlphaBalance>>>, // Lifetime emission earned per UID
}

impl<AccountId> SelectiveMetagraph<AccountId>
where
    AccountId: TypeInfo + Encode + Decode + Clone,
{
    pub fn merge_value(&mut self, other: &Self, metagraph_index: usize) {
        match SelectiveMetagraphIndex::from_index(metagraph_index) {
            Some(SelectiveMetagraphIndex::Netuid) => self.netuid = other.netuid,
            Some(SelectiveMetagraphIndex::Name) => self.name = other.name.clone(),
            Some(SelectiveMetagraphIndex::Symbol) => self.symbol = other.symbol.clone(),
            Some(SelectiveMetagraphIndex::Identity) => self.identity = other.identity.clone(),
            Some(SelectiveMetagraphIndex::NetworkRegisteredAt) => {
                self.network_registered_at = other.network_registered_at
            }
            Some(SelectiveMetagraphIndex::OwnerHotkey) => {
                self.owner_hotkey = other.owner_hotkey.clone()
            }
            Some(SelectiveMetagraphIndex::OwnerColdkey) => {
                self.owner_coldkey = other.owner_coldkey.clone()
            }
            Some(SelectiveMetagraphIndex::Block) => self.block = other.block,
            Some(SelectiveMetagraphIndex::Tempo) => self.tempo = other.tempo,
            Some(SelectiveMetagraphIndex::LastStep) => self.last_step = other.last_step,
            Some(SelectiveMetagraphIndex::BlocksSinceLastStep) => {
                self.blocks_since_last_step = other.blocks_since_last_step
            }
            Some(SelectiveMetagraphIndex::SubnetEmission) => {
                self.subnet_emission = other.subnet_emission
            }
            Some(SelectiveMetagraphIndex::AlphaIn) => self.alpha_in = other.alpha_in,
            Some(SelectiveMetagraphIndex::AlphaOut) => self.alpha_out = other.alpha_out,
            Some(SelectiveMetagraphIndex::TaoIn) => self.tao_in = other.tao_in,
            Some(SelectiveMetagraphIndex::AlphaOutEmission) => {
                self.alpha_out_emission = other.alpha_out_emission
            }
            Some(SelectiveMetagraphIndex::AlphaInEmission) => {
                self.alpha_in_emission = other.alpha_in_emission
            }
            Some(SelectiveMetagraphIndex::TaoInEmission) => {
                self.tao_in_emission = other.tao_in_emission
            }
            Some(SelectiveMetagraphIndex::PendingAlphaEmission) => {
                self.pending_alpha_emission = other.pending_alpha_emission
            }
            Some(SelectiveMetagraphIndex::PendingRootEmission) => {
                self.pending_root_emission = other.pending_root_emission
            }
            Some(SelectiveMetagraphIndex::SubnetVolume) => self.subnet_volume = other.subnet_volume,
            Some(SelectiveMetagraphIndex::MovingPrice) => self.moving_price = other.moving_price,
            Some(SelectiveMetagraphIndex::Rho) => self.rho = other.rho,
            Some(SelectiveMetagraphIndex::Kappa) => self.kappa = other.kappa,
            Some(SelectiveMetagraphIndex::MinAllowedWeights) => {
                self.min_allowed_weights = other.min_allowed_weights
            }
            Some(SelectiveMetagraphIndex::MaxWeightsLimit) => {
                self.max_weights_limit = other.max_weights_limit
            }
            Some(SelectiveMetagraphIndex::WeightsVersion) => {
                self.weights_version = other.weights_version
            }
            Some(SelectiveMetagraphIndex::WeightsRateLimit) => {
                self.weights_rate_limit = other.weights_rate_limit
            }
            Some(SelectiveMetagraphIndex::ActivityCutoff) => {
                self.activity_cutoff = other.activity_cutoff
            }
            Some(SelectiveMetagraphIndex::MaxValidators) => {
                self.max_validators = other.max_validators
            }
            Some(SelectiveMetagraphIndex::NumUids) => self.num_uids = other.num_uids,
            Some(SelectiveMetagraphIndex::MaxUids) => self.max_uids = other.max_uids,
            Some(SelectiveMetagraphIndex::Burn) => self.burn = other.burn,
            Some(SelectiveMetagraphIndex::Difficulty) => self.difficulty = other.difficulty,
            Some(SelectiveMetagraphIndex::RegistrationAllowed) => {
                self.registration_allowed = other.registration_allowed
            }
            Some(SelectiveMetagraphIndex::PowRegistrationAllowed) => {
                self.pow_registration_allowed = other.pow_registration_allowed
            }
            Some(SelectiveMetagraphIndex::ImmunityPeriod) => {
                self.immunity_period = other.immunity_period
            }
            Some(SelectiveMetagraphIndex::MinDifficulty) => {
                self.min_difficulty = other.min_difficulty
            }
            Some(SelectiveMetagraphIndex::MaxDifficulty) => {
                self.max_difficulty = other.max_difficulty
            }
            Some(SelectiveMetagraphIndex::MinBurn) => self.min_burn = other.min_burn,
            Some(SelectiveMetagraphIndex::MaxBurn) => self.max_burn = other.max_burn,
            Some(SelectiveMetagraphIndex::AdjustmentAlpha) => {
                self.adjustment_alpha = other.adjustment_alpha
            }
            Some(SelectiveMetagraphIndex::AdjustmentInterval) => {
                self.adjustment_interval = other.adjustment_interval
            }
            Some(SelectiveMetagraphIndex::TargetRegsPerInterval) => {
                self.target_regs_per_interval = other.target_regs_per_interval
            }
            Some(SelectiveMetagraphIndex::MaxRegsPerBlock) => {
                self.max_regs_per_block = other.max_regs_per_block
            }
            Some(SelectiveMetagraphIndex::ServingRateLimit) => {
                self.serving_rate_limit = other.serving_rate_limit
            }
            Some(SelectiveMetagraphIndex::CommitRevealWeightsEnabled) => {
                self.commit_reveal_weights_enabled = other.commit_reveal_weights_enabled
            }
            Some(SelectiveMetagraphIndex::CommitRevealPeriod) => {
                self.commit_reveal_period = other.commit_reveal_period
            }
            Some(SelectiveMetagraphIndex::LiquidAlphaEnabled) => {
                self.liquid_alpha_enabled = other.liquid_alpha_enabled
            }
            Some(SelectiveMetagraphIndex::AlphaHigh) => self.alpha_high = other.alpha_high,
            Some(SelectiveMetagraphIndex::AlphaLow) => self.alpha_low = other.alpha_low,
            Some(SelectiveMetagraphIndex::BondsMovingAvg) => {
                self.bonds_moving_avg = other.bonds_moving_avg
            }
            Some(SelectiveMetagraphIndex::Hotkeys) => self.hotkeys = other.hotkeys.clone(),
            Some(SelectiveMetagraphIndex::Coldkeys) => self.coldkeys = other.coldkeys.clone(),
            Some(SelectiveMetagraphIndex::Identities) => self.identities = other.identities.clone(),
            Some(SelectiveMetagraphIndex::Axons) => self.axons = other.axons.clone(),
            Some(SelectiveMetagraphIndex::Active) => self.active = other.active.clone(),
            Some(SelectiveMetagraphIndex::ValidatorPermit) => {
                self.validator_permit = other.validator_permit.clone()
            }
            Some(SelectiveMetagraphIndex::PruningScore) => {
                self.pruning_score = other.pruning_score.clone()
            }
            Some(SelectiveMetagraphIndex::LastUpdate) => {
                self.last_update = other.last_update.clone()
            }
            Some(SelectiveMetagraphIndex::Emission) => self.emission = other.emission.clone(),
            Some(SelectiveMetagraphIndex::Dividends) => self.dividends = other.dividends.clone(),
            Some(SelectiveMetagraphIndex::Incentives) => self.incentives = other.incentives.clone(),
            Some(SelectiveMetagraphIndex::Consensus) => self.consensus = other.consensus.clone(),
            Some(SelectiveMetagraphIndex::Trust) => self.trust = other.trust.clone(),
            Some(SelectiveMetagraphIndex::Rank) => self.rank = other.rank.clone(),
            Some(SelectiveMetagraphIndex::BlockAtRegistration) => {
                self.block_at_registration = other.block_at_registration.clone()
            }
            Some(SelectiveMetagraphIndex::AlphaStake) => {
                self.alpha_stake = other.alpha_stake.clone()
            }
            Some(SelectiveMetagraphIndex::TaoStake) => self.tao_stake = other.tao_stake.clone(),
            Some(SelectiveMetagraphIndex::TotalStake) => {
                self.total_stake = other.total_stake.clone()
            }
            Some(SelectiveMetagraphIndex::TaoDividendsPerHotkey) => {
                self.tao_dividends_per_hotkey = other.tao_dividends_per_hotkey.clone()
            }
            Some(SelectiveMetagraphIndex::AlphaDividendsPerHotkey) => {
                self.alpha_dividends_per_hotkey = other.alpha_dividends_per_hotkey.clone()
            }
            Some(SelectiveMetagraphIndex::Validators) => self.validators = other.validators.clone(),
            Some(SelectiveMetagraphIndex::Commitments) => {
                self.commitments = other.commitments.clone()
            }
            Some(SelectiveMetagraphIndex::CollateralLocked) => {
                self.collateral_locked = other.collateral_locked.clone()
            }
            Some(SelectiveMetagraphIndex::CollateralMin) => {
                self.collateral_min = other.collateral_min.clone()
            }
            Some(SelectiveMetagraphIndex::CollateralEarned) => {
                self.collateral_earned = other.collateral_earned.clone()
            }
            None => {}
        };
    }
}

impl<AccountId> Default for SelectiveMetagraph<AccountId>
where
    AccountId: TypeInfo + Encode + Decode + Clone,
{
    fn default() -> Self {
        Self {
            netuid: NetUid::ROOT.into(),
            name: None,
            symbol: None,
            identity: None,
            network_registered_at: None,
            owner_hotkey: None,
            owner_coldkey: None,
            block: None,
            tempo: None,
            last_step: None,
            blocks_since_last_step: None,
            subnet_emission: None,
            alpha_in: None,
            alpha_out: None,
            tao_in: None,
            alpha_out_emission: None,
            alpha_in_emission: None,
            tao_in_emission: None,
            pending_alpha_emission: None,
            pending_root_emission: None,
            subnet_volume: None,
            moving_price: None,
            rho: None,
            kappa: None,
            min_allowed_weights: None,
            max_weights_limit: None,
            weights_version: None,
            weights_rate_limit: None,
            activity_cutoff: None,
            max_validators: None,
            num_uids: None,
            max_uids: None,
            burn: None,
            difficulty: None,
            registration_allowed: None,
            pow_registration_allowed: None,
            immunity_period: None,
            min_difficulty: None,
            max_difficulty: None,
            min_burn: None,
            max_burn: None,
            adjustment_alpha: None,
            adjustment_interval: None,
            target_regs_per_interval: None,
            max_regs_per_block: None,
            serving_rate_limit: None,
            commit_reveal_weights_enabled: None,
            commit_reveal_period: None,
            liquid_alpha_enabled: None,
            alpha_high: None,
            alpha_low: None,
            bonds_moving_avg: None,
            hotkeys: None,
            coldkeys: None,
            identities: None,
            axons: None,
            active: None,
            validator_permit: None,
            pruning_score: None,
            last_update: None,
            emission: None,
            dividends: None,
            incentives: None,
            consensus: None,
            trust: None,
            rank: None,
            block_at_registration: None,
            alpha_stake: None,
            tao_stake: None,
            total_stake: None,
            tao_dividends_per_hotkey: None,
            alpha_dividends_per_hotkey: None,
            validators: None,
            commitments: None,
            collateral_locked: None,
            collateral_min: None,
            collateral_earned: None,
        }
    }
}

#[derive(Decode, Encode, TypeInfo, Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum SelectiveMetagraphIndex {
    Netuid = 0,
    Name = 1,
    Symbol = 2,
    Identity = 3,
    NetworkRegisteredAt = 4,
    OwnerHotkey = 5,
    OwnerColdkey = 6,
    Block = 7,
    Tempo = 8,
    LastStep = 9,
    BlocksSinceLastStep = 10,
    SubnetEmission = 11,
    AlphaIn = 12,
    AlphaOut = 13,
    TaoIn = 14,
    AlphaOutEmission = 15,
    AlphaInEmission = 16,
    TaoInEmission = 17,
    PendingAlphaEmission = 18,
    PendingRootEmission = 19,
    SubnetVolume = 20,
    MovingPrice = 21,
    Rho = 22,
    Kappa = 23,
    MinAllowedWeights = 24,
    MaxWeightsLimit = 25,
    WeightsVersion = 26,
    WeightsRateLimit = 27,
    ActivityCutoff = 28,
    MaxValidators = 29,
    NumUids = 30,
    MaxUids = 31,
    Burn = 32,
    Difficulty = 33,
    RegistrationAllowed = 34,
    PowRegistrationAllowed = 35,
    ImmunityPeriod = 36,
    MinDifficulty = 37,
    MaxDifficulty = 38,
    MinBurn = 39,
    MaxBurn = 40,
    AdjustmentAlpha = 41,
    AdjustmentInterval = 42,
    TargetRegsPerInterval = 43,
    MaxRegsPerBlock = 44,
    ServingRateLimit = 45,
    CommitRevealWeightsEnabled = 46,
    CommitRevealPeriod = 47,
    LiquidAlphaEnabled = 48,
    AlphaHigh = 49,
    AlphaLow = 50,
    BondsMovingAvg = 51,
    Hotkeys = 52,
    Coldkeys = 53,
    Identities = 54,
    Axons = 55,
    Active = 56,
    ValidatorPermit = 57,
    PruningScore = 58,
    LastUpdate = 59,
    Emission = 60,
    Dividends = 61,
    Incentives = 62,
    Consensus = 63,
    Trust = 64,
    Rank = 65,
    BlockAtRegistration = 66,
    AlphaStake = 67,
    TaoStake = 68,
    TotalStake = 69,
    TaoDividendsPerHotkey = 70,
    AlphaDividendsPerHotkey = 71,
    Validators = 72,
    Commitments = 73,
    CollateralLocked = 74,
    CollateralMin = 75,
    CollateralEarned = 76,
}

/// Evaluate each requested field once without restricting legacy input lengths.
/// Retain unknown indices so RPC callers can query newer runtime field layouts.
pub fn normalize_metagraph_indices(mut indices: Vec<u16>) -> Vec<u16> {
    indices.sort_unstable();
    indices.dedup();
    indices
}

impl SelectiveMetagraphIndex {
    /// All supported selective metagraph/mechagraph field selectors in canonical
    /// index order (`0..ALL.len()`).
    pub const ALL: [Self; 77] = [
        Self::Netuid,
        Self::Name,
        Self::Symbol,
        Self::Identity,
        Self::NetworkRegisteredAt,
        Self::OwnerHotkey,
        Self::OwnerColdkey,
        Self::Block,
        Self::Tempo,
        Self::LastStep,
        Self::BlocksSinceLastStep,
        Self::SubnetEmission,
        Self::AlphaIn,
        Self::AlphaOut,
        Self::TaoIn,
        Self::AlphaOutEmission,
        Self::AlphaInEmission,
        Self::TaoInEmission,
        Self::PendingAlphaEmission,
        Self::PendingRootEmission,
        Self::SubnetVolume,
        Self::MovingPrice,
        Self::Rho,
        Self::Kappa,
        Self::MinAllowedWeights,
        Self::MaxWeightsLimit,
        Self::WeightsVersion,
        Self::WeightsRateLimit,
        Self::ActivityCutoff,
        Self::MaxValidators,
        Self::NumUids,
        Self::MaxUids,
        Self::Burn,
        Self::Difficulty,
        Self::RegistrationAllowed,
        Self::PowRegistrationAllowed,
        Self::ImmunityPeriod,
        Self::MinDifficulty,
        Self::MaxDifficulty,
        Self::MinBurn,
        Self::MaxBurn,
        Self::AdjustmentAlpha,
        Self::AdjustmentInterval,
        Self::TargetRegsPerInterval,
        Self::MaxRegsPerBlock,
        Self::ServingRateLimit,
        Self::CommitRevealWeightsEnabled,
        Self::CommitRevealPeriod,
        Self::LiquidAlphaEnabled,
        Self::AlphaHigh,
        Self::AlphaLow,
        Self::BondsMovingAvg,
        Self::Hotkeys,
        Self::Coldkeys,
        Self::Identities,
        Self::Axons,
        Self::Active,
        Self::ValidatorPermit,
        Self::PruningScore,
        Self::LastUpdate,
        Self::Emission,
        Self::Dividends,
        Self::Incentives,
        Self::Consensus,
        Self::Trust,
        Self::Rank,
        Self::BlockAtRegistration,
        Self::AlphaStake,
        Self::TaoStake,
        Self::TotalStake,
        Self::TaoDividendsPerHotkey,
        Self::AlphaDividendsPerHotkey,
        Self::Validators,
        Self::Commitments,
        Self::CollateralLocked,
        Self::CollateralMin,
        Self::CollateralEarned,
    ];

    /// Numeric selector accepted by `get_selective_metagraph` and `get_selective_mechagraph`.
    pub const fn as_index(self) -> u16 {
        self as u16
    }

    /// Resolve a numeric field index to its typed selector.
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    /// Corresponding field name on [`SelectiveMetagraph`].
    pub const fn field_name(self) -> &'static str {
        match self {
            Self::Netuid => "netuid",
            Self::Name => "name",
            Self::Symbol => "symbol",
            Self::Identity => "identity",
            Self::NetworkRegisteredAt => "network_registered_at",
            Self::OwnerHotkey => "owner_hotkey",
            Self::OwnerColdkey => "owner_coldkey",
            Self::Block => "block",
            Self::Tempo => "tempo",
            Self::LastStep => "last_step",
            Self::BlocksSinceLastStep => "blocks_since_last_step",
            Self::SubnetEmission => "subnet_emission",
            Self::AlphaIn => "alpha_in",
            Self::AlphaOut => "alpha_out",
            Self::TaoIn => "tao_in",
            Self::AlphaOutEmission => "alpha_out_emission",
            Self::AlphaInEmission => "alpha_in_emission",
            Self::TaoInEmission => "tao_in_emission",
            Self::PendingAlphaEmission => "pending_alpha_emission",
            Self::PendingRootEmission => "pending_root_emission",
            Self::SubnetVolume => "subnet_volume",
            Self::MovingPrice => "moving_price",
            Self::Rho => "rho",
            Self::Kappa => "kappa",
            Self::MinAllowedWeights => "min_allowed_weights",
            Self::MaxWeightsLimit => "max_weights_limit",
            Self::WeightsVersion => "weights_version",
            Self::WeightsRateLimit => "weights_rate_limit",
            Self::ActivityCutoff => "activity_cutoff",
            Self::MaxValidators => "max_validators",
            Self::NumUids => "num_uids",
            Self::MaxUids => "max_uids",
            Self::Burn => "burn",
            Self::Difficulty => "difficulty",
            Self::RegistrationAllowed => "registration_allowed",
            Self::PowRegistrationAllowed => "pow_registration_allowed",
            Self::ImmunityPeriod => "immunity_period",
            Self::MinDifficulty => "min_difficulty",
            Self::MaxDifficulty => "max_difficulty",
            Self::MinBurn => "min_burn",
            Self::MaxBurn => "max_burn",
            Self::AdjustmentAlpha => "adjustment_alpha",
            Self::AdjustmentInterval => "adjustment_interval",
            Self::TargetRegsPerInterval => "target_regs_per_interval",
            Self::MaxRegsPerBlock => "max_regs_per_block",
            Self::ServingRateLimit => "serving_rate_limit",
            Self::CommitRevealWeightsEnabled => "commit_reveal_weights_enabled",
            Self::CommitRevealPeriod => "commit_reveal_period",
            Self::LiquidAlphaEnabled => "liquid_alpha_enabled",
            Self::AlphaHigh => "alpha_high",
            Self::AlphaLow => "alpha_low",
            Self::BondsMovingAvg => "bonds_moving_avg",
            Self::Hotkeys => "hotkeys",
            Self::Coldkeys => "coldkeys",
            Self::Identities => "identities",
            Self::Axons => "axons",
            Self::Active => "active",
            Self::ValidatorPermit => "validator_permit",
            Self::PruningScore => "pruning_score",
            Self::LastUpdate => "last_update",
            Self::Emission => "emission",
            Self::Dividends => "dividends",
            Self::Incentives => "incentives",
            Self::Consensus => "consensus",
            Self::Trust => "trust",
            Self::Rank => "rank",
            Self::BlockAtRegistration => "block_at_registration",
            Self::AlphaStake => "alpha_stake",
            Self::TaoStake => "tao_stake",
            Self::TotalStake => "total_stake",
            Self::TaoDividendsPerHotkey => "tao_dividends_per_hotkey",
            Self::AlphaDividendsPerHotkey => "alpha_dividends_per_hotkey",
            Self::Validators => "validators",
            Self::Commitments => "commitments",
            Self::CollateralLocked => "collateral_locked",
            Self::CollateralMin => "collateral_min",
            Self::CollateralEarned => "collateral_earned",
        }
    }
}
impl<T: Config> Pallet<T> {
    pub fn get_metagraph(netuid: NetUid) -> Option<Metagraph<T::AccountId>> {
        if !Self::is_subnet_reportable(netuid) {
            return None;
        }

        let n: u16 = Self::get_subnetwork_n(netuid);
        let mut hotkeys: Vec<T::AccountId> = vec![];
        let mut coldkeys: Vec<T::AccountId> = vec![];
        let mut block_at_registration: Vec<Compact<u64>> = vec![];
        let mut identities: Vec<Option<ChainIdentityOfV2>> = vec![];
        let mut axons: Vec<AxonInfo> = vec![];
        for uid in 0..n {
            let hotkey = Keys::<T>::get(netuid, uid);
            let coldkey = Owner::<T>::get(hotkey.clone());
            hotkeys.push(hotkey.clone());
            coldkeys.push(coldkey.clone());
            block_at_registration.push(BlockAtRegistration::<T>::get(netuid, uid).into());
            identities.push(IdentitiesV2::<T>::get(coldkey.clone()));
            axons.push(Self::get_axon_info(netuid, &hotkey));
        }
        let mut tao_dividends_per_hotkey: Vec<(T::AccountId, Compact<TaoBalance>)> = vec![];
        let mut alpha_dividends_per_hotkey: Vec<(T::AccountId, Compact<AlphaBalance>)> = vec![];
        for hotkey in hotkeys.clone() {
            // Tao dividends were removed
            let tao_divs = TaoBalance::ZERO;
            let alpha_divs = AlphaDividendsPerSubnet::<T>::get(netuid, hotkey.clone());
            tao_dividends_per_hotkey.push((hotkey.clone(), tao_divs.into()));
            alpha_dividends_per_hotkey.push((hotkey.clone(), alpha_divs.into()));
        }
        let current_block: u64 = Pallet::<T>::get_current_block_as_u64();
        let last_step = LastMechansimStepBlock::<T>::get(netuid);
        let blocks_since_last_step: u64 = current_block.saturating_sub(last_step);
        let (total_stake_fl, alpha_stake_fl, tao_stake_fl): (
            Vec<I64F64>,
            Vec<I64F64>,
            Vec<I64F64>,
        ) = Self::get_reported_stake_weights_for_network(netuid);

        let subnet_volume = SubnetVolume::<T>::get(netuid);
        let (collateral_locked, collateral_min, collateral_earned) =
            Self::collateral_vectors(netuid);
        Some(Metagraph {
            // Subnet index
            netuid: netuid.into(), // subnet index.

            // Name and symbol
            name: Self::get_name_for_subnet(netuid)
                .into_iter()
                .map(Compact)
                .collect(), // Name
            symbol: TokenSymbol::<T>::get(netuid)
                .into_iter()
                .map(Compact)
                .collect(), // Symbol.
            identity: SubnetIdentitiesV3::<T>::get(netuid), // identity information.
            network_registered_at: NetworkRegisteredAt::<T>::get(netuid).into(), // block at registration

            // Keys for owner.
            owner_hotkey: SubnetOwnerHotkey::<T>::get(netuid), // Owner hotkey
            owner_coldkey: SubnetOwner::<T>::get(netuid),      // Owner Coldkey

            // Tempo terms.
            block: current_block.into(),           // Block at call.
            tempo: Self::get_tempo(netuid).into(), // epoch tempo
            last_step: LastMechansimStepBlock::<T>::get(netuid).into(), // last epoch
            blocks_since_last_step: blocks_since_last_step.into(), // blocks since last epoch.

            // Subnet emission terms
            subnet_emission: 0.into(),                        // DEPRECATED
            alpha_in: SubnetAlphaIn::<T>::get(netuid).into(), // amount of alpha in reserve
            alpha_out: SubnetAlphaOut::<T>::get(netuid).into(), // amount of alpha outstanding
            tao_in: SubnetTAO::<T>::get(netuid).into(),       // amount of tao injected per block
            alpha_out_emission: SubnetAlphaOutEmission::<T>::get(netuid).into(), // amount injected in alpha reserves per block
            alpha_in_emission: SubnetAlphaInEmission::<T>::get(netuid).into(), // amount injected outstanding per block
            tao_in_emission: SubnetTaoInEmission::<T>::get(netuid).into(), // amount of tao injected per block
            pending_alpha_emission: PendingValidatorEmission::<T>::get(netuid)
                .saturating_add(PendingServerEmission::<T>::get(netuid))
                .into(), // pending alpha to be distributed
            pending_root_emission: TaoBalance::ZERO.into(), // panding tao for root divs to be distributed
            subnet_volume: subnet_volume.into(),
            moving_price: SubnetMovingPrice::<T>::get(netuid),

            // Hparams for epoch
            rho: Self::get_rho(netuid).into(), // subnet rho param
            kappa: Self::get_kappa(netuid).into(), // subnet kappa param

            // Validator params
            min_allowed_weights: Self::get_min_allowed_weights(netuid).into(), // min allowed weights per val
            max_weights_limit: Self::get_max_weight_limit(netuid).into(),      // max allowed weight
            weights_version: Self::get_weights_version_key(netuid).into(), // allowed weights version
            weights_rate_limit: Self::get_weights_set_rate_limit(netuid).into(), // rate limit on weights.
            activity_cutoff: Self::get_activity_cutoff_blocks(netuid).into(), // validator weights cut off period in blocks
            max_validators: Self::get_max_allowed_validators(netuid).into(), // max allowed validators.

            // Registration
            num_uids: Self::get_subnetwork_n(netuid).into(),
            max_uids: Self::get_max_allowed_uids(netuid).into(),
            registration_allowed: Self::get_network_registration_allowed(netuid), // allows registrations.
            pow_registration_allowed: Self::get_network_pow_registration_allowed(netuid), // allows pow registrations.
            difficulty: Self::get_difficulty_as_u64(netuid).into(), // current difficulty.
            burn: Self::get_burn(netuid).into(),
            immunity_period: Self::get_immunity_period(netuid).into(), // subnet miner immunity period
            min_difficulty: Self::get_min_difficulty(netuid).into(),   // min pow difficulty
            max_difficulty: Self::get_max_difficulty(netuid).into(),   // max pow difficulty
            min_burn: Self::get_min_burn(netuid).into(),               // min tao burn
            max_burn: Self::get_max_burn(netuid).into(),               // max tao burn
            adjustment_alpha: Self::get_adjustment_alpha(netuid).into(), // adjustment speed for registration params.
            adjustment_interval: Self::get_adjustment_interval(netuid).into(), // pow and burn adjustment interval
            target_regs_per_interval: Self::get_target_registrations_per_interval(netuid).into(), // target registrations per interval
            max_regs_per_block: Self::get_max_registrations_per_block(netuid).into(), // max registrations per block.
            serving_rate_limit: Self::get_serving_rate_limit(netuid).into(), // axon serving rate limit

            // CR
            commit_reveal_weights_enabled: Self::get_commit_reveal_weights_enabled(netuid), // Is CR enabled.
            commit_reveal_period: Self::get_reveal_period(netuid).into(), // Commit reveal interval

            // Bonds
            liquid_alpha_enabled: Self::get_liquid_alpha_enabled(netuid), // Bonds liquid enabled.
            alpha_high: Self::get_alpha_values(netuid).1.into(),          // Alpha param high
            alpha_low: Self::get_alpha_values(netuid).0.into(),           // Alpha param low
            bonds_moving_avg: Self::get_bonds_moving_average(netuid).into(), // Bonds moving avg

            // Metagraph info.
            hotkeys,  // hotkey per UID
            coldkeys, // coldkey per UID
            axons,    // Axon information per UID.
            identities,
            active: Active::<T>::get(netuid), // Active per UID
            validator_permit: ValidatorPermit::<T>::get(netuid), // Val permit per UID
            pruning_score: Vec::new(),        // Deprecated: no longer computed
            last_update: LastUpdate::<T>::get(NetUidStorageIndex::from(netuid))
                .into_iter()
                .map(Compact::from)
                .collect(), // Last update per UID
            emission: Emission::<T>::get(netuid)
                .into_iter()
                .map(Compact::from)
                .collect(), // Emission per UID
            dividends: Dividends::<T>::get(netuid)
                .into_iter()
                .map(Compact::from)
                .collect(), // Dividends per UID
            incentives: Incentive::<T>::get(NetUidStorageIndex::from(netuid))
                .into_iter()
                .map(Compact::from)
                .collect(), // Mining incentives per UID
            consensus: Consensus::<T>::get(netuid)
                .into_iter()
                .map(Compact::from)
                .collect(), // Consensus per UID
            trust: Vec::new(),                // Deprecated: no longer computed
            rank: Vec::new(),                 // Deprecated: no longer computed
            block_at_registration,            // Reg block per UID
            alpha_stake: alpha_stake_fl
                .iter()
                .map(|xi| Compact::from(AlphaBalance::from(fixed64_to_u64(*xi))))
                .collect::<Vec<Compact<AlphaBalance>>>(), // Alpha staked per UID
            tao_stake: tao_stake_fl
                .iter()
                .map(|xi| Compact::from(TaoBalance::from(fixed64_to_u64(*xi))))
                .collect::<Vec<Compact<TaoBalance>>>(), // TAO staked per UID
            total_stake: total_stake_fl
                .iter()
                .map(|xi| Compact::from(TaoBalance::from(fixed64_to_u64(*xi))))
                .collect::<Vec<Compact<TaoBalance>>>(), // Total stake per UID

            // Dividend break down.
            tao_dividends_per_hotkey,
            alpha_dividends_per_hotkey,

            // Miner collateral.
            collateral_locked,
            collateral_min,
            collateral_earned,
        })
    }
    pub fn get_all_metagraphs() -> Vec<Option<Metagraph<T::AccountId>>> {
        let netuids = Self::get_all_reportable_subnet_netuids();
        let mut metagraphs = Vec::<Option<Metagraph<T::AccountId>>>::new();
        for netuid in netuids.clone().iter() {
            metagraphs.push(Self::get_metagraph(*netuid));
        }
        metagraphs
    }

    pub fn get_mechagraph(netuid: NetUid, mecid: MechId) -> Option<Metagraph<T::AccountId>> {
        // This is a reporting wrapper, so do not use `ensure_mechanism_exists`: that helper is
        // intentionally operational and rejects a subnet as soon as `NetworksAdded` is cleared.
        if !Self::is_subnet_reportable(netuid) || MechanismCountCurrent::<T>::get(netuid) <= mecid {
            return None;
        }

        // Get netuid metagraph
        let maybe_meta = Self::get_metagraph(netuid);
        if let Some(mut meta) = maybe_meta {
            let netuid_index = Self::get_mechanism_storage_index(netuid, mecid);

            // Update with mechanism information
            meta.netuid = NetUid::from(u16::from(netuid_index)).into();
            meta.last_update = LastUpdate::<T>::get(netuid_index)
                .into_iter()
                .map(Compact::from)
                .collect();
            meta.incentives = Incentive::<T>::get(netuid_index)
                .into_iter()
                .map(Compact::from)
                .collect();

            Some(meta)
        } else {
            None
        }
    }

    pub fn get_all_mechagraphs() -> Vec<Option<Metagraph<T::AccountId>>> {
        let netuids = Self::get_all_reportable_subnet_netuids();
        let mut metagraphs = Vec::<Option<Metagraph<T::AccountId>>>::new();
        for netuid in netuids.clone().iter() {
            let mechanism_count = u8::from(MechanismCountCurrent::<T>::get(netuid));
            for mecid in 0..mechanism_count {
                metagraphs.push(Self::get_mechagraph(*netuid, MechId::from(mecid)));
            }
        }
        metagraphs
    }

    /// Supported selective metagraph/mechagraph field selectors as `(index, field_name)` pairs.
    pub fn get_selective_metagraph_fields() -> Vec<(u16, Vec<u8>)> {
        SelectiveMetagraphIndex::ALL
            .iter()
            .map(|field| (field.as_index(), field.field_name().as_bytes().to_vec()))
            .collect()
    }

    pub fn get_selective_metagraph_v2(
        netuid: NetUid,
        fields: Vec<SelectiveMetagraphIndex>,
    ) -> Option<SelectiveMetagraph<T::AccountId>> {
        let metagraph_indexes = fields
            .into_iter()
            .map(SelectiveMetagraphIndex::as_index)
            .collect();
        Self::get_selective_metagraph(netuid, metagraph_indexes)
    }

    pub fn get_selective_mechagraph_v2(
        netuid: NetUid,
        mecid: MechId,
        fields: Vec<SelectiveMetagraphIndex>,
    ) -> Option<SelectiveMetagraph<T::AccountId>> {
        let metagraph_indexes = fields
            .into_iter()
            .map(SelectiveMetagraphIndex::as_index)
            .collect();
        Self::get_selective_mechagraph(netuid, mecid, metagraph_indexes)
    }

    pub fn get_selective_metagraph(
        netuid: NetUid,
        metagraph_indexes: Vec<u16>,
    ) -> Option<SelectiveMetagraph<T::AccountId>> {
        let metagraph_indexes = normalize_metagraph_indices(metagraph_indexes);
        if !Self::is_subnet_reportable(netuid) {
            None
        } else {
            let mut result = SelectiveMetagraph::default();
            for index in metagraph_indexes.iter() {
                let value = Self::get_single_selective_metagraph(netuid, *index);
                result.merge_value(&value, *index as usize);
            }
            Some(result)
        }
    }

    pub fn get_selective_mechagraph(
        netuid: NetUid,
        mecid: MechId,
        metagraph_indexes: Vec<u16>,
    ) -> Option<SelectiveMetagraph<T::AccountId>> {
        let metagraph_indexes = normalize_metagraph_indices(metagraph_indexes);
        if !Self::is_subnet_reportable(netuid) {
            None
        } else {
            let mut result = SelectiveMetagraph::default();

            for index in metagraph_indexes.iter() {
                let value = Self::get_single_selective_mechagraph(netuid, mecid, *index);
                result.merge_value(&value, *index as usize);
            }
            // always include netuid even the metagraph_indexes doesn't contain it
            result.netuid = netuid.into();

            Some(result)
        }
    }

    fn get_single_selective_metagraph(
        netuid: NetUid,
        metagraph_index: u16,
    ) -> SelectiveMetagraph<T::AccountId> {
        match SelectiveMetagraphIndex::from_index(metagraph_index as usize) {
            // Name and symbol
            Some(SelectiveMetagraphIndex::Netuid) => SelectiveMetagraph {
                netuid: netuid.into(),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::Name) => SelectiveMetagraph {
                netuid: netuid.into(),
                name: Some(
                    Self::get_name_for_subnet(netuid)
                        .into_iter()
                        .map(Compact)
                        .collect(),
                ),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::Symbol) => SelectiveMetagraph {
                netuid: netuid.into(),
                symbol: Some(
                    TokenSymbol::<T>::get(netuid)
                        .into_iter()
                        .map(Compact)
                        .collect(),
                ),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::Identity) => SelectiveMetagraph {
                netuid: netuid.into(),
                identity: Some(SubnetIdentitiesV3::<T>::get(netuid)),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::NetworkRegisteredAt) => SelectiveMetagraph {
                netuid: netuid.into(),
                network_registered_at: Some(NetworkRegisteredAt::<T>::get(netuid).into()),
                ..Default::default()
            },

            // Keys for owner.
            Some(SelectiveMetagraphIndex::OwnerHotkey) => SelectiveMetagraph {
                netuid: netuid.into(),
                owner_hotkey: Some(SubnetOwnerHotkey::<T>::get(netuid)),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::OwnerColdkey) => SelectiveMetagraph {
                netuid: netuid.into(),
                owner_coldkey: Some(SubnetOwner::<T>::get(netuid)),
                ..Default::default()
            },

            // Tempo terms.
            Some(SelectiveMetagraphIndex::Block) => SelectiveMetagraph {
                netuid: netuid.into(),
                block: Some(Pallet::<T>::get_current_block_as_u64().into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::Tempo) => SelectiveMetagraph {
                netuid: netuid.into(),
                tempo: Some(Self::get_tempo(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::LastStep) => SelectiveMetagraph {
                netuid: netuid.into(),
                last_step: Some(LastMechansimStepBlock::<T>::get(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::BlocksSinceLastStep) => {
                let current_block: u64 = Pallet::<T>::get_current_block_as_u64();
                let last_step = LastMechansimStepBlock::<T>::get(netuid);
                let blocks_since_last_step: u64 = current_block.saturating_sub(last_step);
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    blocks_since_last_step: Some(blocks_since_last_step.into()),
                    ..Default::default()
                }
            }

            // Subnet emission terms
            Some(SelectiveMetagraphIndex::SubnetEmission) => SelectiveMetagraph {
                netuid: netuid.into(),
                subnet_emission: Some(0.into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::AlphaIn) => SelectiveMetagraph {
                netuid: netuid.into(),
                alpha_in: Some(SubnetAlphaIn::<T>::get(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::AlphaOut) => SelectiveMetagraph {
                netuid: netuid.into(),
                alpha_out: Some(SubnetAlphaOut::<T>::get(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::TaoIn) => SelectiveMetagraph {
                netuid: netuid.into(),
                tao_in: Some(SubnetTAO::<T>::get(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::AlphaOutEmission) => SelectiveMetagraph {
                netuid: netuid.into(),
                alpha_out_emission: Some(SubnetAlphaOutEmission::<T>::get(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::AlphaInEmission) => SelectiveMetagraph {
                netuid: netuid.into(),
                alpha_in_emission: Some(SubnetAlphaInEmission::<T>::get(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::TaoInEmission) => SelectiveMetagraph {
                netuid: netuid.into(),
                tao_in_emission: Some(SubnetTaoInEmission::<T>::get(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::PendingAlphaEmission) => SelectiveMetagraph {
                netuid: netuid.into(),
                pending_alpha_emission: Some(
                    PendingValidatorEmission::<T>::get(netuid)
                        .saturating_add(PendingServerEmission::<T>::get(netuid))
                        .into(),
                ),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::PendingRootEmission) => SelectiveMetagraph {
                netuid: netuid.into(),
                pending_root_emission: Some(TaoBalance::from(0u64).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::SubnetVolume) => SelectiveMetagraph {
                netuid: netuid.into(),
                subnet_volume: Some(SubnetVolume::<T>::get(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::MovingPrice) => SelectiveMetagraph {
                netuid: netuid.into(),
                moving_price: Some(SubnetMovingPrice::<T>::get(netuid)),
                ..Default::default()
            },

            // Hparams for epoch
            Some(SelectiveMetagraphIndex::Rho) => SelectiveMetagraph {
                netuid: netuid.into(),
                rho: Some(Self::get_rho(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::Kappa) => SelectiveMetagraph {
                netuid: netuid.into(),
                kappa: Some(Self::get_kappa(netuid).into()),
                ..Default::default()
            },

            // Validator params
            Some(SelectiveMetagraphIndex::MinAllowedWeights) => SelectiveMetagraph {
                netuid: netuid.into(),
                min_allowed_weights: Some(Self::get_min_allowed_weights(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::MaxWeightsLimit) => SelectiveMetagraph {
                netuid: netuid.into(),
                max_weights_limit: Some(Self::get_max_weight_limit(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::WeightsVersion) => SelectiveMetagraph {
                netuid: netuid.into(),
                weights_version: Some(Self::get_weights_version_key(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::WeightsRateLimit) => SelectiveMetagraph {
                netuid: netuid.into(),
                weights_rate_limit: Some(Self::get_weights_set_rate_limit(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::ActivityCutoff) => SelectiveMetagraph {
                netuid: netuid.into(),
                activity_cutoff: Some(Self::get_activity_cutoff_blocks(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::MaxValidators) => SelectiveMetagraph {
                netuid: netuid.into(),
                max_validators: Some(Self::get_max_allowed_validators(netuid).into()),
                ..Default::default()
            },

            // Registration
            Some(SelectiveMetagraphIndex::NumUids) => SelectiveMetagraph {
                netuid: netuid.into(),
                num_uids: Some(Self::get_subnetwork_n(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::MaxUids) => SelectiveMetagraph {
                netuid: netuid.into(),
                max_uids: Some(Self::get_max_allowed_uids(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::RegistrationAllowed) => SelectiveMetagraph {
                netuid: netuid.into(),
                registration_allowed: Some(Self::get_network_registration_allowed(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::PowRegistrationAllowed) => SelectiveMetagraph {
                netuid: netuid.into(),
                pow_registration_allowed: Some(
                    Self::get_network_pow_registration_allowed(netuid).into(),
                ),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::Difficulty) => SelectiveMetagraph {
                netuid: netuid.into(),
                difficulty: Some(Self::get_difficulty_as_u64(netuid).into()),
                ..Default::default()
            },

            Some(SelectiveMetagraphIndex::Burn) => SelectiveMetagraph {
                netuid: netuid.into(),
                burn: Some(Self::get_burn(netuid).into()),
                ..Default::default()
            },

            Some(SelectiveMetagraphIndex::ImmunityPeriod) => SelectiveMetagraph {
                netuid: netuid.into(),
                immunity_period: Some(Self::get_immunity_period(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::MinDifficulty) => SelectiveMetagraph {
                netuid: netuid.into(),
                min_difficulty: Some(Self::get_min_difficulty(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::MaxDifficulty) => SelectiveMetagraph {
                netuid: netuid.into(),
                max_difficulty: Some(Self::get_max_difficulty(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::MinBurn) => SelectiveMetagraph {
                netuid: netuid.into(),
                min_burn: Some(Self::get_min_burn(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::MaxBurn) => SelectiveMetagraph {
                netuid: netuid.into(),
                max_burn: Some(Self::get_max_burn(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::AdjustmentAlpha) => SelectiveMetagraph {
                netuid: netuid.into(),
                adjustment_alpha: Some(Self::get_adjustment_alpha(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::AdjustmentInterval) => SelectiveMetagraph {
                netuid: netuid.into(),
                adjustment_interval: Some(Self::get_adjustment_interval(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::TargetRegsPerInterval) => SelectiveMetagraph {
                netuid: netuid.into(),
                target_regs_per_interval: Some(
                    Self::get_target_registrations_per_interval(netuid).into(),
                ),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::MaxRegsPerBlock) => SelectiveMetagraph {
                netuid: netuid.into(),
                max_regs_per_block: Some(Self::get_max_registrations_per_block(netuid).into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::ServingRateLimit) => SelectiveMetagraph {
                netuid: netuid.into(),
                serving_rate_limit: Some(Self::get_serving_rate_limit(netuid).into()),
                ..Default::default()
            },

            // CR
            Some(SelectiveMetagraphIndex::CommitRevealWeightsEnabled) => SelectiveMetagraph {
                netuid: netuid.into(),
                commit_reveal_weights_enabled: Some(Self::get_commit_reveal_weights_enabled(
                    netuid,
                )),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::CommitRevealPeriod) => SelectiveMetagraph {
                netuid: netuid.into(),
                commit_reveal_period: Some(Self::get_reveal_period(netuid).into()),
                ..Default::default()
            },

            // Bonds
            Some(SelectiveMetagraphIndex::LiquidAlphaEnabled) => SelectiveMetagraph {
                netuid: netuid.into(),
                liquid_alpha_enabled: Some(Self::get_liquid_alpha_enabled(netuid)),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::AlphaHigh) => SelectiveMetagraph {
                netuid: netuid.into(),
                alpha_high: Some(Self::get_alpha_values(netuid).1.into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::AlphaLow) => SelectiveMetagraph {
                netuid: netuid.into(),
                alpha_low: Some(Self::get_alpha_values(netuid).0.into()),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::BondsMovingAvg) => SelectiveMetagraph {
                netuid: netuid.into(),
                bonds_moving_avg: Some(Self::get_bonds_moving_average(netuid).into()),
                ..Default::default()
            },

            // Metagraph info.
            Some(SelectiveMetagraphIndex::Hotkeys) => {
                let n: u16 = Self::get_subnetwork_n(netuid);
                let mut hotkeys: Vec<T::AccountId> = vec![];
                for uid in 0..n {
                    let hotkey = Keys::<T>::get(netuid, uid);
                    hotkeys.push(hotkey.clone());
                }

                SelectiveMetagraph {
                    netuid: netuid.into(),
                    hotkeys: Some(hotkeys),
                    ..Default::default()
                }
            }
            Some(SelectiveMetagraphIndex::Coldkeys) => {
                let n: u16 = Self::get_subnetwork_n(netuid);
                let mut coldkeys: Vec<T::AccountId> = vec![];
                for uid in 0..n {
                    let hotkey = Keys::<T>::get(netuid, uid);
                    let coldkey = Owner::<T>::get(hotkey.clone());
                    coldkeys.push(coldkey.clone());
                }
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    coldkeys: Some(coldkeys),
                    ..Default::default()
                }
            }
            Some(SelectiveMetagraphIndex::Identities) => {
                let n: u16 = Self::get_subnetwork_n(netuid);
                let mut identities: Vec<Option<ChainIdentityOfV2>> = vec![];
                for uid in 0..n {
                    let hotkey = Keys::<T>::get(netuid, uid);
                    let coldkey = Owner::<T>::get(hotkey.clone());
                    identities.push(IdentitiesV2::<T>::get(coldkey.clone()));
                }
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    identities: Some(identities),
                    ..Default::default()
                }
            }
            Some(SelectiveMetagraphIndex::Axons) => {
                let n: u16 = Self::get_subnetwork_n(netuid);
                let mut axons: Vec<AxonInfo> = vec![];
                for uid in 0..n {
                    let hotkey = Keys::<T>::get(netuid, uid);
                    axons.push(Self::get_axon_info(netuid, &hotkey));
                }
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    axons: Some(axons),
                    ..Default::default()
                }
            }
            Some(SelectiveMetagraphIndex::Active) => SelectiveMetagraph {
                netuid: netuid.into(),
                active: Some(Active::<T>::get(netuid)),
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::ValidatorPermit) => SelectiveMetagraph {
                netuid: netuid.into(),
                validator_permit: Some(ValidatorPermit::<T>::get(netuid)),
                ..Default::default()
            },

            Some(SelectiveMetagraphIndex::PruningScore) => SelectiveMetagraph {
                netuid: netuid.into(),
                pruning_score: Some(Vec::new()), // Deprecated: no longer computed
                ..Default::default()
            },

            Some(SelectiveMetagraphIndex::LastUpdate) => SelectiveMetagraph {
                netuid: netuid.into(),
                last_update: Some(
                    LastUpdate::<T>::get(NetUidStorageIndex::from(netuid))
                        .into_iter()
                        .map(Compact::from)
                        .collect(),
                ),
                ..Default::default()
            },

            Some(SelectiveMetagraphIndex::Emission) => SelectiveMetagraph {
                netuid: netuid.into(),
                emission: Some(
                    Emission::<T>::get(netuid)
                        .into_iter()
                        .map(Compact::from)
                        .collect(),
                ),
                ..Default::default()
            },

            Some(SelectiveMetagraphIndex::Dividends) => SelectiveMetagraph {
                netuid: netuid.into(),
                dividends: Some(
                    Dividends::<T>::get(netuid)
                        .into_iter()
                        .map(Compact::from)
                        .collect(),
                ),
                ..Default::default()
            },

            Some(SelectiveMetagraphIndex::Incentives) => SelectiveMetagraph {
                netuid: netuid.into(),
                incentives: Some(
                    Incentive::<T>::get(NetUidStorageIndex::from(netuid))
                        .into_iter()
                        .map(Compact::from)
                        .collect(),
                ),
                ..Default::default()
            },

            Some(SelectiveMetagraphIndex::Consensus) => SelectiveMetagraph {
                netuid: netuid.into(),
                consensus: Some(
                    Consensus::<T>::get(netuid)
                        .into_iter()
                        .map(Compact::from)
                        .collect(),
                ),
                ..Default::default()
            },

            Some(SelectiveMetagraphIndex::Trust) => SelectiveMetagraph {
                netuid: netuid.into(),
                trust: Some(Vec::new()), // Deprecated: no longer computed
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::Rank) => SelectiveMetagraph {
                netuid: netuid.into(),
                rank: Some(Vec::new()), // Deprecated: no longer computed
                ..Default::default()
            },
            Some(SelectiveMetagraphIndex::BlockAtRegistration) => {
                let n: u16 = Self::get_subnetwork_n(netuid);
                let mut block_at_registration: Vec<Compact<u64>> = vec![];
                for uid in 0..n {
                    block_at_registration.push(BlockAtRegistration::<T>::get(netuid, uid).into());
                }
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    block_at_registration: Some(block_at_registration),
                    ..Default::default()
                }
            }
            Some(SelectiveMetagraphIndex::AlphaStake) => {
                let (_, alpha_stake_fl, _): (Vec<I64F64>, Vec<I64F64>, Vec<I64F64>) =
                    Self::get_reported_stake_weights_for_network(netuid);
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    alpha_stake: Some(
                        alpha_stake_fl
                            .iter()
                            .map(|xi| Compact::from(AlphaBalance::from(fixed64_to_u64(*xi))))
                            .collect::<Vec<Compact<AlphaBalance>>>(),
                    ),
                    ..Default::default()
                }
            }
            Some(SelectiveMetagraphIndex::TaoStake) => {
                let (_, _, tao_stake_fl): (Vec<I64F64>, Vec<I64F64>, Vec<I64F64>) =
                    Self::get_reported_stake_weights_for_network(netuid);
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    tao_stake: Some(
                        tao_stake_fl
                            .iter()
                            .map(|xi| Compact::from(TaoBalance::from(fixed64_to_u64(*xi))))
                            .collect::<Vec<Compact<TaoBalance>>>(),
                    ),
                    ..Default::default()
                }
            }
            Some(SelectiveMetagraphIndex::TotalStake) => {
                let (total_stake_fl, _, _): (Vec<I64F64>, Vec<I64F64>, Vec<I64F64>) =
                    Self::get_reported_stake_weights_for_network(netuid);
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    total_stake: Some(
                        total_stake_fl
                            .iter()
                            .map(|xi| Compact::from(TaoBalance::from(fixed64_to_u64(*xi))))
                            .collect::<Vec<Compact<TaoBalance>>>(),
                    ),
                    ..Default::default()
                }
            }

            // Dividend break down.
            Some(SelectiveMetagraphIndex::TaoDividendsPerHotkey) => {
                let n: u16 = Self::get_subnetwork_n(netuid);
                let mut hotkeys: Vec<T::AccountId> = vec![];
                for uid in 0..n {
                    let hotkey = Keys::<T>::get(netuid, uid);
                    hotkeys.push(hotkey.clone());
                }
                let mut tao_dividends_per_hotkey: Vec<(T::AccountId, Compact<TaoBalance>)> = vec![];
                for hotkey in hotkeys.clone() {
                    // Tao dividends were removed
                    let tao_divs = TaoBalance::ZERO;
                    tao_dividends_per_hotkey.push((hotkey.clone(), tao_divs.into()));
                }
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    tao_dividends_per_hotkey: Some(tao_dividends_per_hotkey),
                    ..Default::default()
                }
            }
            Some(SelectiveMetagraphIndex::AlphaDividendsPerHotkey) => {
                let mut alpha_dividends_per_hotkey: Vec<(T::AccountId, Compact<AlphaBalance>)> =
                    vec![];
                let n: u16 = Self::get_subnetwork_n(netuid);
                let mut hotkeys: Vec<T::AccountId> = vec![];

                for uid in 0..n {
                    let hotkey = Keys::<T>::get(netuid, uid);
                    hotkeys.push(hotkey.clone());
                }

                for hotkey in hotkeys.clone() {
                    let alpha_divs = AlphaDividendsPerSubnet::<T>::get(netuid, hotkey.clone());
                    alpha_dividends_per_hotkey.push((hotkey.clone(), alpha_divs.into()));
                }
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    alpha_dividends_per_hotkey: Some(alpha_dividends_per_hotkey),
                    ..Default::default()
                }
            }
            Some(SelectiveMetagraphIndex::Validators) => Self::get_validators(netuid),
            Some(SelectiveMetagraphIndex::Commitments) => Self::get_commitments(netuid),
            Some(SelectiveMetagraphIndex::CollateralLocked) => {
                let (locked, _, _) = Self::collateral_vectors(netuid);
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    collateral_locked: Some(locked),
                    ..Default::default()
                }
            }
            Some(SelectiveMetagraphIndex::CollateralMin) => {
                let (_, min, _) = Self::collateral_vectors(netuid);
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    collateral_min: Some(min),
                    ..Default::default()
                }
            }
            Some(SelectiveMetagraphIndex::CollateralEarned) => {
                let (_, _, earned) = Self::collateral_vectors(netuid);
                SelectiveMetagraph {
                    netuid: netuid.into(),
                    collateral_earned: Some(earned),
                    ..Default::default()
                }
            }
            None => SelectiveMetagraph {
                // Subnet index
                netuid: netuid.into(),
                ..Default::default()
            },
        }
    }

    /// Per-UID miner-collateral vectors: (locked, floor, lifetime earned).
    /// Zero entries for hotkeys without a collateral entry.
    fn collateral_vectors(
        netuid: NetUid,
    ) -> (
        Vec<Compact<AlphaBalance>>,
        Vec<Compact<AlphaBalance>>,
        Vec<Compact<AlphaBalance>>,
    ) {
        let n: u16 = Self::get_subnetwork_n(netuid);
        let mut locked_vec: Vec<Compact<AlphaBalance>> = Vec::with_capacity(n as usize);
        let mut min_vec: Vec<Compact<AlphaBalance>> = Vec::with_capacity(n as usize);
        let mut earned_vec: Vec<Compact<AlphaBalance>> = Vec::with_capacity(n as usize);
        for uid in 0..n {
            let hotkey = Keys::<T>::get(netuid, uid);
            let coldkey = Owner::<T>::get(&hotkey);
            let (locked, min_locked, earned) =
                MinerCollateral::<T>::get((netuid, &hotkey, &coldkey))
                    .map(|s| (s.locked, s.min_locked, s.earned))
                    .unwrap_or((AlphaBalance::ZERO, AlphaBalance::ZERO, AlphaBalance::ZERO));
            locked_vec.push(locked.into());
            min_vec.push(min_locked.into());
            earned_vec.push(earned.into());
        }
        (locked_vec, min_vec, earned_vec)
    }

    fn get_single_selective_mechagraph(
        netuid: NetUid,
        mecid: MechId,
        metagraph_index: u16,
    ) -> SelectiveMetagraph<T::AccountId> {
        let netuid_index = Self::get_mechanism_storage_index(netuid, mecid);

        // Default to netuid, replace as needed for mecid
        match SelectiveMetagraphIndex::from_index(metagraph_index as usize) {
            Some(SelectiveMetagraphIndex::Incentives) => SelectiveMetagraph {
                netuid: netuid.into(),
                incentives: Some(
                    Incentive::<T>::get(netuid_index)
                        .into_iter()
                        .map(Compact::from)
                        .collect(),
                ),
                ..Default::default()
            },

            Some(SelectiveMetagraphIndex::LastUpdate) => SelectiveMetagraph {
                netuid: netuid.into(),
                last_update: Some(
                    LastUpdate::<T>::get(netuid_index)
                        .into_iter()
                        .map(Compact::from)
                        .collect(),
                ),
                ..Default::default()
            },

            _ => {
                let mut meta = Self::get_single_selective_metagraph(netuid, metagraph_index);
                // Replace netuid with index
                meta.netuid = NetUid::from(u16::from(netuid_index)).into();
                meta
            }
        }
    }

    fn get_validators(netuid: NetUid) -> SelectiveMetagraph<T::AccountId> {
        let stake_threshold = Self::get_stake_threshold();
        let hotkeys: Vec<(u16, T::AccountId)> =
            <Keys<T> as IterableStorageDoubleMap<NetUid, u16, T::AccountId>>::iter_prefix(netuid)
                .collect();
        let validator_permits: Vec<bool> = Self::get_validator_permit(netuid);

        // filter according to validator_permits
        let hotkeys: Vec<&(u16, T::AccountId)> = hotkeys
            .iter()
            .filter(|(uid, _)| *validator_permits.get(*uid as usize).unwrap_or(&false))
            .collect::<Vec<_>>();

        // map hotkeys to validators with stake
        let mut validators: Vec<(u16, I64F64)> = hotkeys
            .iter()
            .map(|(uid, hotkey)| {
                let stake = Self::get_stake_weights_for_hotkey_on_subnet(hotkey, netuid);
                (*uid, stake.0)
            })
            .collect();

        // sort validators by stake
        validators.sort_by(|a, b| a.1.cmp(&b.1));

        let validators: Vec<Compact<u16>> = validators
            .iter()
            .filter(|(_uid, stake)| *stake > stake_threshold)
            .map(|(uid, _)| Compact::from(*uid))
            .collect::<Vec<_>>();

        SelectiveMetagraph {
            // Subnet index
            netuid: netuid.into(),
            validators: Some(validators),
            ..Default::default()
        }
    }

    fn get_commitments(netuid: NetUid) -> SelectiveMetagraph<T::AccountId> {
        let commitments = <T as Config>::GetCommitments::get_commitments(netuid);
        let commitments: Vec<(T::AccountId, Vec<Compact<u8>>)> = commitments
            .iter()
            .map(|(account, commitment)| {
                let compact_commitment = commitment
                    .iter()
                    .map(|c| Compact::from(*c))
                    .collect::<Vec<Compact<u8>>>();
                (account.clone(), compact_commitment)
            })
            .collect();

        SelectiveMetagraph {
            commitments: Some(commitments),
            ..Default::default()
        }
    }
}

#[test]
fn selective_metagraph_indices_accept_repetitions_and_preserve_unknown_fields() {
    assert_eq!(normalize_metagraph_indices(vec![]), Vec::<u16>::new());
    assert_eq!(normalize_metagraph_indices(vec![54; 1_024]), vec![54]);
    assert_eq!(
        normalize_metagraph_indices(vec![u16::MAX, 54, 1, u16::MAX, 54]),
        vec![1, 54, u16::MAX]
    );
    let all: Vec<_> = (0..=u16::MAX).collect();
    let repeated = all.iter().rev().chain(all.iter()).copied().collect();
    assert_eq!(normalize_metagraph_indices(repeated), all);
}

#[test]
fn selective_graph_getters_preserve_legacy_results_for_long_selections() {
    use crate::tests::mock::{SubtensorModule, add_network, new_test_ext};
    use sp_core::U256;

    new_test_ext(1).execute_with(|| {
        let netuid = NetUid::from(1);
        add_network(netuid, 1, 0);
        SubtensorModule::append_neuron(netuid, &U256::from(30), 0);
        for mecid in [None, Some(MechId::from(0))] {
            let get = |indices| match mecid {
                None => SubtensorModule::get_selective_metagraph(netuid, indices),
                Some(mecid) => SubtensorModule::get_selective_mechagraph(netuid, mecid, indices),
            };
            let once = get(vec![54, 52, 1]);
            assert!(once.is_some(), "the test subnet is reportable");
            let once = once.unwrap_or_default();
            assert_eq!(once.hotkeys.as_ref().map(Vec::len), Some(1));
            assert_eq!(once.identities.as_ref().map(Vec::len), Some(1));
            assert_eq!(get(vec![54, 1, 52, 54, 52, 1]), Some(once));
            assert_eq!(get(vec![u16::MAX]), get(vec![]));
            assert_eq!(get(vec![u16::MAX; 1_024]), get(vec![]));
            assert_eq!(get(vec![54; 1_024]), get(vec![54]));
            let repeated = [54, 52, 1, 59, 62, u16::MAX].repeat(128);
            assert_eq!(get(repeated), get(vec![1, 52, 54, 59, 62]));
            let all = (0..=SelectiveMetagraphIndex::CollateralEarned as u16).collect();
            assert!(get(all).is_some());
        }
    });
}

#[test]
fn test_selective_metagraph() {
    let mut metagraph = SelectiveMetagraph::<u32>::default();
    let expected = SelectiveMetagraph::<u32> {
        netuid: NetUid::ROOT.into(),
        name: None,
        symbol: None,
        identity: None,
        network_registered_at: None,
        owner_hotkey: None,
        owner_coldkey: None,
        block: None,
        tempo: None,
        last_step: None,
        blocks_since_last_step: None,
        subnet_emission: None,
        alpha_in: None,
        alpha_out: None,
        tao_in: None,
        alpha_out_emission: None,
        alpha_in_emission: None,
        tao_in_emission: None,
        pending_alpha_emission: None,
        pending_root_emission: None,
        subnet_volume: None,
        moving_price: None,
        rho: None,
        kappa: None,
        min_allowed_weights: None,
        max_weights_limit: None,
        weights_version: None,
        weights_rate_limit: None,
        activity_cutoff: None,
        max_validators: None,
        num_uids: None,
        max_uids: None,
        burn: None,
        difficulty: None,
        registration_allowed: None,
        pow_registration_allowed: None,
        immunity_period: None,
        min_difficulty: None,
        max_difficulty: None,
        min_burn: None,
        max_burn: None,
        adjustment_alpha: None,
        adjustment_interval: None,
        target_regs_per_interval: None,
        max_regs_per_block: None,
        serving_rate_limit: None,
        commit_reveal_weights_enabled: None,
        commit_reveal_period: None,
        liquid_alpha_enabled: None,
        alpha_high: None,
        alpha_low: None,
        bonds_moving_avg: None,
        hotkeys: None,
        coldkeys: None,
        identities: None,
        axons: None,
        active: None,
        validator_permit: None,
        pruning_score: None,
        last_update: None,
        emission: None,
        dividends: None,
        incentives: None,
        consensus: None,
        trust: None,
        rank: None,
        block_at_registration: None,
        alpha_stake: None,
        tao_stake: None,
        total_stake: None,
        tao_dividends_per_hotkey: None,
        alpha_dividends_per_hotkey: None,
        validators: None,
        commitments: None,
        collateral_locked: None,
        collateral_min: None,
        collateral_earned: None,
    };

    // test init value
    assert_eq!(metagraph, expected);

    let wrong_index: usize = 100;
    let metagraph_name = SelectiveMetagraph::<u32> {
        netuid: NetUid::ROOT.into(),
        name: Some(vec![1_u8].into_iter().map(Compact).collect()),
        ..Default::default()
    };

    // test merge function
    metagraph.merge_value(&metagraph_name, wrong_index);
    assert!(metagraph.name.is_none());

    let name_index: usize = 1;
    metagraph.merge_value(&metagraph_name, name_index);
    assert!(metagraph.name.is_some());

    let alph_low_index: usize = 50;
    let metagraph_alpha_low = SelectiveMetagraph::<u32> {
        netuid: NetUid::ROOT.into(),
        alpha_low: Some(0_u16.into()),
        ..Default::default()
    };
    assert!(metagraph.alpha_low.is_none());
    metagraph.merge_value(&metagraph_alpha_low, alph_low_index);
    assert!(metagraph.alpha_low.is_some());
}

#[test]
fn selective_metagraph_index_matches_scale_discriminants_and_struct_fields() {
    use crate::tests::mock::SubtensorModule;

    let fields = SubtensorModule::get_selective_metagraph_fields();
    assert_eq!(fields.len(), SelectiveMetagraphIndex::ALL.len());

    let mut registry = scale_info::Registry::new();
    let struct_ty_id = registry.register_type(&scale_info::meta_type::<SelectiveMetagraph<u32>>());
    let enum_ty_id = registry.register_type(&scale_info::meta_type::<SelectiveMetagraphIndex>());
    let portable: scale_info::PortableRegistry = registry.into();

    let Some(struct_ty) = portable.resolve(struct_ty_id.id) else {
        panic!("SelectiveMetagraph type missing from registry");
    };
    let scale_info::TypeDef::Composite(struct_fields) = &struct_ty.type_def else {
        panic!("SelectiveMetagraph must be a composite struct");
    };
    let Some(enum_ty) = portable.resolve(enum_ty_id.id) else {
        panic!("SelectiveMetagraphIndex type missing from registry");
    };
    let scale_info::TypeDef::Variant(enum_variants) = &enum_ty.type_def else {
        panic!("SelectiveMetagraphIndex must be an enum");
    };

    assert_eq!(
        struct_fields.fields.len(),
        SelectiveMetagraphIndex::ALL.len()
    );
    assert_eq!(
        enum_variants.variants.len(),
        SelectiveMetagraphIndex::ALL.len()
    );

    for (pos, &selector) in SelectiveMetagraphIndex::ALL.iter().enumerate() {
        let Ok(expected_u16) = u16::try_from(pos) else {
            panic!("variant position overflowed u16");
        };
        let Ok(expected_u8) = u8::try_from(pos) else {
            panic!("variant position overflowed u8");
        };
        assert_eq!(selector.as_index(), expected_u16);
        assert_eq!(SelectiveMetagraphIndex::from_index(pos), Some(selector));
        assert_eq!(selector.encode(), vec![expected_u8]);
        assert_eq!(
            SelectiveMetagraphIndex::decode(&mut &[expected_u8][..]),
            Ok(selector)
        );
        assert_eq!(
            fields.get(pos),
            Some(&(expected_u16, selector.field_name().as_bytes().to_vec()))
        );
        assert_eq!(
            struct_fields
                .fields
                .get(pos)
                .and_then(|f| f.name.as_deref()),
            Some(selector.field_name())
        );
        assert_eq!(
            enum_variants.variants.get(pos).map(|v| v.index),
            Some(expected_u8)
        );
    }

    assert_eq!(
        SelectiveMetagraphIndex::from_index(SelectiveMetagraphIndex::ALL.len()),
        None
    );
}

#[test]
fn selective_graph_v2_matches_numeric_getters() {
    use crate::tests::mock::{SubtensorModule, add_network, new_test_ext};
    use sp_core::U256;

    new_test_ext(1).execute_with(|| {
        let netuid = NetUid::from(1);
        let missing = NetUid::from(99);
        add_network(netuid, 1, 0);
        SubtensorModule::append_neuron(netuid, &U256::from(30), 0);

        let subset = vec![
            SelectiveMetagraphIndex::Identities,
            SelectiveMetagraphIndex::Hotkeys,
            SelectiveMetagraphIndex::Name,
            SelectiveMetagraphIndex::Hotkeys,
            SelectiveMetagraphIndex::LastUpdate,
            SelectiveMetagraphIndex::Incentives,
            SelectiveMetagraphIndex::TotalStake,
        ];
        let numeric: Vec<u16> = subset.iter().map(|s| s.as_index()).collect();

        assert_eq!(
            SubtensorModule::get_selective_metagraph_v2(netuid, subset.clone()),
            SubtensorModule::get_selective_metagraph(netuid, numeric.clone())
        );
        assert_eq!(
            SubtensorModule::get_selective_mechagraph_v2(netuid, MechId::from(0), subset.clone()),
            SubtensorModule::get_selective_mechagraph(netuid, MechId::from(0), numeric.clone())
        );
        assert_eq!(
            SubtensorModule::get_selective_metagraph_v2(
                netuid,
                SelectiveMetagraphIndex::ALL.to_vec()
            ),
            SubtensorModule::get_selective_metagraph(
                netuid,
                SelectiveMetagraphIndex::ALL
                    .iter()
                    .map(|s| s.as_index())
                    .collect()
            )
        );
        assert_eq!(
            SubtensorModule::get_selective_metagraph_v2(netuid, vec![]),
            SubtensorModule::get_selective_metagraph(netuid, vec![])
        );
        assert_eq!(
            SubtensorModule::get_selective_metagraph_v2(missing, subset.clone()),
            None
        );
        assert_eq!(
            SubtensorModule::get_selective_mechagraph_v2(missing, MechId::from(0), subset),
            None
        );
    });
}
