//! Benchmarks for `pallet_rails`.
//!
//! An order takes one of many routes, and the routes differ in what they cost. So the
//! settlement of an order (`execute_*`) and `bridge_out` have a benchmark for each route
//! that can be the heaviest, and an attestation that settles an order is weighed for the
//! highest of them:
//!
//! - `execute`: the stablecoin for canonical TAO, which needs no staking;
//! - `execute_stable_for_alpha` and `execute_stable_for_credits`: a mint, a swap, and a
//!   stake or a spend at a service;
//! - `execute_alpha_for_alpha`, `execute_alpha_for_stable` and
//!   `execute_alpha_for_credits`: an unstake, and then a stake, a swap and a burn, or a
//!   spend at a service;
//! - `execute_alpha_for_alpha_refunded`: a route that fails at its last step, so that the
//!   hub does all the work, discards it, and queues the refund;
//! - `bridge_out` and `bridge_out_for_alpha`: a swap and a burn, or a swap and a stake.
//!
//! Every other route does a part of what one of these does. On the runtime the
//! benchmarks stake, unstake and spend through the real staking pallet
//! ([`RailsStaking`]), with the hub's vault as the staker, as an order does in
//! production. `open_market` opens an index on an empty subnet, so its call adds
//! `RailsStaking::open_index_weight()` for a subnet at its largest.
//!
//! Every order and exit is counted against the limits of its chain. The benchmarks'
//! chain has as many portals as the hub serves ([`MAX_CHAIN_PORTALS`]), so the escrow
//! cap reads what each of them has outstanding, and each subnet that an order names has
//! an hourly rate of its own, so the hub reads that too. A change of the limits queues a
//! message for every portal: `set_bridge_limits` and `set_bridge_netuid_limit` queue
//! all of them.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::arithmetic_side_effects
)]

use alloc::vec::Vec;
use frame_benchmarking::v2::*;
use frame_support::{
    BoundedVec,
    traits::{EnsureOrigin, Get, fungible::Mutate},
};
use frame_system::RawOrigin;
use sp_core::{H160, H256};
use sp_runtime::Permill;
use subtensor_runtime_common::{
    AlphaBalance, GammaBalance, NetUid, TaoBalance, TusdBalance,
    rails::{BasketId, BridgeId, BridgeRecipient, ChainLimits, OriginChain, StableAsset},
};

use crate::{
    AlphaSupply, Attestation, Authorities, AuthorityEpoch, BasketRulesOf, BasketSupply, Baskets,
    BridgeAuthorities, BridgeLimits, Call, ChainPortals, Config, Constituent, Constituents,
    CurrencyOf, Destination, Error, Guardian, LimitsVersion, MAX_AUTHORITIES,
    MAX_BASKET_VALIDATORS, MAX_CHAIN_PORTALS, Market, Markets, MaxOrderSlots, Message, NativeAsset,
    NetuidLimits, NextMessage, NextOrder, Order, OrderLimit, Outbox, Outcome, Pallet, Paused,
    Pending, RailsStaking, Receipt, Receipts, Signatures, SpokeAsset, StartTarget, TaoCap,
    TaoSupply, TokenName, TokenSymbol, Tokens, ValidatorBaskets, transport,
};

const UNIT: u64 = 1_000_000_000;
/// The order slots of the benchmarks' bridge.
const ORDER_SLOTS: u32 = 4;
/// A bridge that only the benchmarks use.
const BRIDGE: BridgeId = 4_000_000_000;
const DOMAIN: u32 = 4_000_000_000;
/// The chain of the benchmarks' bridge, and of the other portals that share its limits.
const CHAIN: OriginChain = OriginChain::Evm(8453);
/// Limits that admit every order of the benchmarks.
const LIMITS: ChainLimits = ChainLimits {
    escrow_cap: TusdBalance::new(u64::MAX / 2),
    per_message: TusdBalance::new(u64::MAX / 2),
    chain_hourly: TusdBalance::new(u64::MAX / 2),
    netuid_hourly: TusdBalance::new(u64::MAX / 2),
    min_deposit: TusdBalance::new(1),
    basket_hourly: TusdBalance::new(u64::MAX / 2),
    basket_cap: TusdBalance::new(u64::MAX / 2),
};

fn portal() -> H256 {
    H256::repeat_byte(0xB7)
}

fn wallet() -> H160 {
    H160::repeat_byte(0xC3)
}

fn admin<T: Config>() -> Result<T::RuntimeOrigin, BenchmarkError> {
    <T as Config>::AdminOrigin::try_successful_origin().map_err(|_| BenchmarkError::Weightless)
}

/// A live bridge, canonical TAO on the bridge's spoke, and a pool to trade in. Returns an
/// account that stands for the relayer: it has no power on the hub.
fn rails<T: Config>() -> Result<T::AccountId, BenchmarkError> {
    let origin = <T as pallet_tusd::Config>::AdminOrigin::try_successful_origin()
        .map_err(|_| BenchmarkError::Weightless)?;
    pallet_tusd::Pallet::<T>::set_bridge(
        origin.clone(),
        BRIDGE,
        pallet_tusd::BridgeRoute {
            origin: CHAIN,
            domain: DOMAIN,
            portal: portal(),
            asset: StableAsset::Usdc,
        },
        TusdBalance::from(u64::MAX / 2),
        TusdBalance::from(u64::MAX / 2),
        1,
    )?;
    pallet_tusd::Pallet::<T>::set_bridge_enabled(origin.clone(), BRIDGE, true)?;
    // The chain has as many portals as the hub serves. Each can take a message.
    let mut portals = ChainPortals::<T>::get(CHAIN);
    portals.truncate(0);
    for other in 1..MAX_CHAIN_PORTALS {
        let bridge = BRIDGE.saturating_sub(other);
        pallet_tusd::Pallet::<T>::set_bridge(
            origin.clone(),
            bridge,
            pallet_tusd::BridgeRoute {
                origin: CHAIN,
                domain: DOMAIN.saturating_sub(other),
                portal: H256::from_low_u64_be(u64::from(other)),
                asset: StableAsset::Usdc,
            },
            TusdBalance::from(u64::MAX / 2),
            TusdBalance::from(u64::MAX / 2),
            1,
        )?;
        pallet_tusd::Pallet::<T>::set_bridge_enabled(origin.clone(), bridge, true)?;
        portals
            .try_push(bridge)
            .map_err(|_| BenchmarkError::Stop("the chain has too many portals"))?;
    }
    portals
        .try_push(BRIDGE)
        .map_err(|_| BenchmarkError::Stop("the chain has too many portals"))?;
    ChainPortals::<T>::insert(CHAIN, portals);
    BridgeLimits::<T>::insert(CHAIN, LIMITS);

    let provider: T::AccountId = account("provider", 0, 0);
    pallet_liquidity_book::Pallet::<T>::benchmark_seed(&provider, 100)?;

    let gateway: T::AccountId = account("relayer", 0, 0);
    Pallet::<T>::register_token(admin::<T>()?, BRIDGE, SpokeAsset::Tao, wallet())?;
    TaoCap::<T>::insert(BRIDGE, TaoBalance::from(u64::MAX / 2));

    // The hub has taken as many orders as it keeps receipts of.
    let kept = T::ReceiptsKept::get();
    NextOrder::<T>::insert(BRIDGE, kept);
    // The portal holds order slots, so that an order uses one and its answer raises the
    // limit by one, as in production.
    MaxOrderSlots::<T>::insert(BRIDGE, ORDER_SLOTS);
    OrderLimit::<T>::insert(BRIDGE, kept.saturating_add(u64::from(ORDER_SLOTS)));
    Ok(gateway)
}

/// The next order of the benchmarks' bridge: `amount` of `source` for `destination`.
/// The order drops the oldest receipt that the hub keeps: this makes sure there is one.
fn order<T: Config>(
    source: SpokeAsset,
    amount: u64,
    destination: Destination<T::AccountId>,
    min_out: u64,
) -> Order<T::AccountId> {
    let nonce = NextOrder::<T>::get(BRIDGE);
    if let Some(oldest) = nonce.checked_sub(T::ReceiptsKept::get()) {
        Receipts::<T>::insert(
            BRIDGE,
            oldest,
            Receipt {
                block: 0,
                outcome: Outcome::Skipped,
            },
        );
    }
    Order {
        nonce,
        payer: wallet(),
        source,
        amount,
        destination,
        min_out,
        deadline: u64::MAX,
        coin: 0,
    }
}

/// What became of order `nonce` of the benchmarks' bridge.
fn outcome<T: Config>(nonce: u64) -> Option<Outcome> {
    Receipts::<T>::get(BRIDGE, nonce).map(|receipt| receipt.outcome)
}

/// Whether order `nonce` of the benchmarks' bridge settled.
fn settled<T: Config>(nonce: u64) -> bool {
    matches!(outcome::<T>(nonce), Some(Outcome::Settled { .. }))
}

/// Every message of the benchmarks' bridge that waits is delivered: a benchmark starts
/// with an empty queue, as a bridge with a relayer has.
fn flush<T: Config>(_relayer: &T::AccountId) -> Result<(), BenchmarkError> {
    let nonces: Vec<u64> = Outbox::<T>::iter_prefix(BRIDGE)
        .map(|(nonce, _)| nonce)
        .collect();
    for nonce in nonces {
        Outbox::<T>::remove(BRIDGE, nonce);
        Pending::<T>::mutate(BRIDGE, |pending| *pending = pending.saturating_sub(1));
    }
    crate::PendingSetChanges::<T>::remove(BRIDGE);
    Ok(())
}

/// The bridge key of benchmark validator `index`.
fn bridge_key(index: u32) -> libsecp256k1::SecretKey {
    let mut seed = [7u8; 32];
    seed[..4].copy_from_slice(&index.saturating_add(1).to_be_bytes());
    libsecp256k1::SecretKey::parse(&seed).unwrap()
}

fn bridge_address(index: u32) -> H160 {
    let public = libsecp256k1::PublicKey::from_secret_key(&bridge_key(index)).serialize();
    let mut bytes = [0u8; 64];
    bytes.copy_from_slice(&public[1..]);
    transport::address_of_uncompressed(&bytes)
}

fn sign_as(index: u32, digest: &[u8; 32]) -> [u8; 65] {
    let (signature, recovery) =
        libsecp256k1::sign(&libsecp256k1::Message::parse(digest), &bridge_key(index));
    let mut bytes = [0u8; 65];
    bytes[..64].copy_from_slice(&signature.serialize());
    bytes[64] = recovery.serialize().saturating_add(27);
    bytes
}

/// As many bridge validators as the hub can have, of whom `threshold` must agree.
fn authorities<T: Config>(threshold: u32) -> Result<(), BenchmarkError> {
    let validators: Authorities =
        BoundedVec::truncate_from((0..MAX_AUTHORITIES).map(bridge_address).collect());
    Pallet::<T>::change_authorities(validators, threshold)?;
    Ok(())
}

/// A market on a subnet where the hub's vault can stake, with its alpha token listed on
/// the benchmarks' bridge. Each `index` is another subnet.
fn market<T: Config>(gateway: &T::AccountId, index: u16) -> Result<NetUid, BenchmarkError> {
    let netuid = T::Staking::benchmark_subnet(index);
    // A purchase still reads the subnet's pool against the rules, whatever the pool holds.
    crate::MarketRulesOf::<T>::mutate(|rules| rules.min_pool_tao = TaoBalance::from(0u64));
    Pallet::<T>::open_market(admin::<T>()?, netuid, AlphaBalance::from(u64::MAX / 2))?;
    Pallet::<T>::list_market(admin::<T>()?, netuid, BRIDGE, wallet())?;
    flush::<T>(gateway)?;
    // The subnet has an hourly rate of its own on the chain.
    NetuidLimits::<T>::insert(CHAIN, netuid, LIMITS.netuid_hourly);
    Ok(netuid)
}

/// A market as [`market`] makes one, of whose alpha token the benchmarks' spoke holds
/// some: an order bought it with the stablecoin. Returns the subnet and those shares.
fn market_with_supply<T: Config>(
    gateway: &T::AccountId,
    index: u16,
) -> Result<(NetUid, u64), BenchmarkError> {
    let netuid = market::<T>(gateway, index)?;
    let buy = order::<T>(
        SpokeAsset::Stable,
        4_000 * UNIT,
        Destination::Alpha {
            netuid,
            to: wallet(),
        },
        1,
    );
    let nonce = buy.nonce;
    Pallet::<T>::settle_order(BRIDGE, &buy)?;
    if !settled::<T>(nonce) {
        return Err(BenchmarkError::Stop("the hub did not settle the purchase"));
    }
    flush::<T>(gateway)?;
    Ok((netuid, AlphaSupply::<T>::get(netuid, BRIDGE)))
}

/// The basket of the benchmarks.
const BASKET: BasketId = 1;

fn basket_name() -> (TokenName, TokenSymbol) {
    (
        BoundedVec::truncate_from(b"Bittensor Validator Basket".to_vec()),
        BoundedVec::truncate_from(b"BETA".to_vec()),
    )
}

/// As many validators on root as a basket can have. The first has the weight
/// `first`, and the others share the rest in equal parts. None has a cap that binds.
fn validators<T: Config>(first: Permill) -> Constituents<T::AccountId> {
    validators_from::<T>(0, first)
}

/// As [`validators`], with the root validators from number `start` on.
fn validators_from<T: Config>(start: u16, first: Permill) -> Constituents<T::AccountId> {
    let others = MAX_BASKET_VALIDATORS - 1;
    let rest = Permill::one().deconstruct() - first.deconstruct();
    let list: Vec<_> = (0..MAX_BASKET_VALIDATORS)
        .map(|index| {
            let parts = match index {
                0 => first.deconstruct(),
                // The second takes what the division left.
                1 => rest / others + rest % others,
                _ => rest / others,
            };
            Constituent {
                validator: T::Staking::benchmark_root_validator(start + index as u16),
                weight: Permill::from_parts(parts),
                max_share: Permill::one(),
                max_stake: TaoBalance::from(u64::MAX / 2),
            }
        })
        .collect();
    BoundedVec::truncate_from(list)
}

/// Opens a basket of eight validators with equal weights, that takes purchases as the
/// basket of the first. The hub opens a validator's basket with that validator alone;
/// eight make the orders and the rebalance at their heaviest.
fn open<T: Config>(cap: TaoBalance) -> Result<(), BenchmarkError> {
    let (name, symbol) = basket_name();
    let list = validators::<T>(Permill::from_parts(125_000));
    let first = list
        .first()
        .map(|constituent| constituent.validator.clone())
        .ok_or(BenchmarkError::Stop("no validator"))?;
    Pallet::<T>::do_open_basket(BASKET, name, symbol, cap, list)?;
    ValidatorBaskets::<T>::insert(first, BASKET);
    Ok(())
}

/// A basket of eight validators with equal weights, with its token listed on the
/// benchmarks' bridge.
fn basket<T: Config>(gateway: &T::AccountId) -> Result<(), BenchmarkError> {
    open::<T>(TaoBalance::from(u64::MAX / 2))?;
    Pallet::<T>::list_basket(admin::<T>()?, BASKET, BRIDGE, wallet())?;
    flush::<T>(gateway)
}

/// A basket as [`basket`] makes one, of whose token the benchmarks' spoke holds some:
/// an order bought it with the stablecoin, and every validator holds a part of the
/// stake. Returns those shares.
fn basket_with_supply<T: Config>(gateway: &T::AccountId) -> Result<u64, BenchmarkError> {
    basket::<T>(gateway)?;
    let buy = order::<T>(
        SpokeAsset::Stable,
        40_000 * UNIT,
        Destination::Basket {
            basket: BASKET,
            to: wallet(),
        },
        1,
    );
    let nonce = buy.nonce;
    Pallet::<T>::settle_order(BRIDGE, &buy)?;
    if !settled::<T>(nonce) {
        return Err(BenchmarkError::Stop("the hub did not settle the purchase"));
    }
    flush::<T>(gateway)?;
    Ok(BasketSupply::<T>::get(BASKET, BRIDGE))
}

/// Whether every validator of the benchmarks' basket holds stake for it.
fn every_validator_holds_stake<T: Config>() -> bool {
    let stakes = Pallet::<T>::basket_stakes(BASKET);
    stakes.len() == MAX_BASKET_VALIDATORS as usize
        && stakes
            .iter()
            .all(|(_, stake)| *stake != TaoBalance::from(0))
}

#[benchmarks]
mod benchmarks {
    use super::*;

    /// The stablecoin for canonical TAO: a mint, a swap, a move to the reserve, a message
    /// and a receipt.
    #[benchmark]
    fn execute() -> Result<(), BenchmarkError> {
        rails::<T>()?;
        // The TAO vault stakes on root: the chain has it open for stake.
        T::Staking::benchmark_root_validator(0);
        let order = order::<T>(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Tao { to: wallet() },
            1,
        );
        let nonce = order.nonce;

        #[block]
        {
            Pallet::<T>::settle_order(BRIDGE, &order)?;
        }

        assert!(settled::<T>(nonce));
        assert!(TaoSupply::<T>::get(BRIDGE) > TaoBalance::from(UNIT));
        assert!(!Receipts::<T>::contains_key(BRIDGE, 0));
        Ok(())
    }

    /// The stablecoin for an alpha token: a mint, a swap, a stake at the subnet's index
    /// hotkey, the vault's shares and a message.
    #[benchmark]
    fn execute_stable_for_alpha() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        let netuid = market::<T>(&gateway, 0)?;
        let order = order::<T>(
            SpokeAsset::Stable,
            4_000 * UNIT,
            Destination::Alpha {
                netuid,
                to: wallet(),
            },
            1,
        );
        let nonce = order.nonce;

        #[block]
        {
            Pallet::<T>::settle_order(BRIDGE, &order)?;
        }

        assert!(settled::<T>(nonce));
        assert!(AlphaSupply::<T>::get(netuid, BRIDGE) > 0);
        Ok(())
    }

    /// The stablecoin for service credits: a mint, a swap, and a purchase of alpha that
    /// is burned and spent as gamma at the service.
    #[benchmark]
    fn execute_stable_for_credits() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        let netuid = market::<T>(&gateway, 0)?;
        let service = T::Staking::benchmark_service(netuid);
        let order = order::<T>(
            SpokeAsset::Stable,
            100 * UNIT,
            Destination::Credits {
                netuid,
                service,
                beneficiary: wallet(),
            },
            1,
        );
        let nonce = order.nonce;

        #[block]
        {
            Pallet::<T>::settle_order(BRIDGE, &order)?;
        }

        assert!(settled::<T>(nonce));
        Ok(())
    }

    /// One alpha token for another: an unstake on one subnet, a stake on the other, the
    /// shares of both vaults and a message.
    #[benchmark]
    fn execute_alpha_for_alpha() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        let (sold, shares) = market_with_supply::<T>(&gateway, 0)?;
        let bought = market::<T>(&gateway, 1)?;
        let order = order::<T>(
            SpokeAsset::Alpha(sold),
            shares / 2,
            Destination::Alpha {
                netuid: bought,
                to: wallet(),
            },
            1,
        );
        let nonce = order.nonce;

        #[block]
        {
            Pallet::<T>::settle_order(BRIDGE, &order)?;
        }

        assert!(settled::<T>(nonce));
        assert!(AlphaSupply::<T>::get(bought, BRIDGE) > 0);
        assert!(AlphaSupply::<T>::get(sold, BRIDGE) < shares);
        Ok(())
    }

    /// An alpha token for the stablecoin: an unstake, a swap, a burn at the bridge and a
    /// message.
    #[benchmark]
    fn execute_alpha_for_stable() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        let (netuid, shares) = market_with_supply::<T>(&gateway, 0)?;
        let order = order::<T>(
            SpokeAsset::Alpha(netuid),
            shares / 2,
            Destination::Stable {
                to: wallet(),
                coin: 0,
            },
            1,
        );
        let nonce = order.nonce;

        #[block]
        {
            Pallet::<T>::settle_order(BRIDGE, &order)?;
        }

        assert!(settled::<T>(nonce));
        assert!(AlphaSupply::<T>::get(netuid, BRIDGE) < shares);
        Ok(())
    }

    /// An alpha token for service credits: an unstake, and a purchase of alpha that is
    /// burned and spent as gamma at the service.
    #[benchmark]
    fn execute_alpha_for_credits() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        let (netuid, shares) = market_with_supply::<T>(&gateway, 0)?;
        let service = T::Staking::benchmark_service(netuid);
        let order = order::<T>(
            SpokeAsset::Alpha(netuid),
            shares / 2,
            Destination::Credits {
                netuid,
                service,
                beneficiary: wallet(),
            },
            1,
        );
        let nonce = order.nonce;

        #[block]
        {
            Pallet::<T>::settle_order(BRIDGE, &order)?;
        }

        assert!(settled::<T>(nonce));
        assert!(AlphaSupply::<T>::get(netuid, BRIDGE) < shares);
        Ok(())
    }

    /// A route that fails at its last step. The order sells one alpha token for another
    /// and asks for more than it can get: the hub unstakes, stakes, finds the shares
    /// short, discards it all, and queues the refund of the tokens that were sold.
    #[benchmark]
    fn execute_alpha_for_alpha_refunded() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        let (sold, shares) = market_with_supply::<T>(&gateway, 0)?;
        let bought = market::<T>(&gateway, 1)?;
        let order = order::<T>(
            SpokeAsset::Alpha(sold),
            shares / 2,
            Destination::Alpha {
                netuid: bought,
                to: wallet(),
            },
            u64::MAX,
        );
        let nonce = order.nonce;
        let tail = NextMessage::<T>::get(BRIDGE);

        #[block]
        {
            Pallet::<T>::settle_order(BRIDGE, &order)?;
        }

        assert_eq!(
            outcome::<T>(nonce),
            Some(Outcome::Refunded {
                error: Error::<T>::SlippageExceeded.into()
            })
        );
        // Nothing of the route is left, and the refund waits for the gateway.
        assert_eq!(AlphaSupply::<T>::get(sold, BRIDGE), shares);
        assert_eq!(AlphaSupply::<T>::get(bought, BRIDGE), 0);
        assert_eq!(NextMessage::<T>::get(BRIDGE), tail + 1);
        Ok(())
    }

    /// An attestation that does not settle an order: a signature of a message, which
    /// the hub checks twice, by a validator of the largest set.
    #[benchmark]
    fn attest() -> Result<(), BenchmarkError> {
        rails::<T>()?;
        authorities::<T>(MAX_AUTHORITIES)?;
        Pallet::<T>::enqueue(BRIDGE, Message::OrderLimit { limit: 0 })?;
        let nonce = NextMessage::<T>::get(BRIDGE) - 1;
        let record = Outbox::<T>::get(BRIDGE, nonce).unwrap();
        let signer = MAX_AUTHORITIES - 1;
        let checkpoint = sign_as(
            signer,
            &transport::checkpoint_digest(
                T::HubDomain::get(),
                Pallet::<T>::hook_id(),
                record.root,
                record.leaf,
                record.id,
            ),
        );
        let attestation = Attestation::Signature {
            bridge: BRIDGE,
            nonce,
            signature: checkpoint,
        };
        let signature = sign_as(
            signer,
            &transport::attestation_digest(
                T::HubDomain::get(),
                Pallet::<T>::genesis_hash(),
                &attestation,
            ),
        );

        #[extrinsic_call]
        _(RawOrigin::None, attestation, signature);

        assert_eq!(Signatures::<T>::get(BRIDGE, nonce).len(), 1);
        Ok(())
    }

    /// A new set of bridge validators, with a message for every portal of the chain.
    #[benchmark]
    fn set_bridge_authorities() -> Result<(), BenchmarkError> {
        rails::<T>()?;
        let validators: Authorities =
            BoundedVec::truncate_from((0..MAX_AUTHORITIES - 1).map(bridge_address).collect());
        Pallet::<T>::change_authorities(validators, 1)?;
        let epoch = AuthorityEpoch::<T>::get();

        #[extrinsic_call]
        add_bridge_authority(
            admin::<T>()? as T::RuntimeOrigin,
            bridge_address(MAX_AUTHORITIES - 1),
        );

        assert_eq!(AuthorityEpoch::<T>::get(), epoch + 1);
        assert_eq!(
            BridgeAuthorities::<T>::get().len(),
            MAX_AUTHORITIES as usize
        );
        Ok(())
    }

    /// The start of every bridge of the chain, none of them started before.
    #[benchmark]
    fn start() -> Result<(), BenchmarkError> {
        rails::<T>()?;
        // The start needs validators to sign it.
        if BridgeAuthorities::<T>::get().is_empty() {
            Pallet::<T>::change_authorities(
                BoundedVec::truncate_from(alloc::vec![bridge_address(0)]),
                1,
            )?;
        }
        let portals = ChainPortals::<T>::take(CHAIN);
        for bridge in portals.iter().copied() {
            pallet_tusd::Pallet::<T>::set_enabled(bridge, false)?;
        }
        // The chain has as many bridges as the hub can serve: no other.
        let others: Vec<u32> = pallet_tusd::Bridges::<T>::iter()
            .filter(|(bridge, terms)| terms.route.origin == CHAIN && !portals.contains(bridge))
            .map(|(bridge, _)| bridge)
            .collect();
        for bridge in others {
            pallet_tusd::Bridges::<T>::remove(bridge);
        }

        #[extrinsic_call]
        _(admin::<T>()? as T::RuntimeOrigin, StartTarget::Chain(CHAIN));

        assert!(pallet_tusd::Bridges::<T>::get(BRIDGE).is_some_and(|terms| terms.enabled));
        Ok(())
    }

    /// TAO for the stablecoin: a swap, a burn at the bridge and a message.
    #[benchmark]
    fn bridge_out() -> Result<(), BenchmarkError> {
        rails::<T>()?;
        let caller: T::AccountId = account("caller", 0, 0);
        CurrencyOf::<T>::set_balance(&caller, TaoBalance::from(100 * UNIT));
        // The bridge releases only what it brought in.
        pallet_tusd::Pallet::<T>::mint(BRIDGE, &caller, TusdBalance::from(100_000 * UNIT))?;
        let tail = NextMessage::<T>::get(BRIDGE);

        #[extrinsic_call]
        _(
            RawOrigin::Signed(caller),
            BRIDGE,
            NativeAsset::Tao,
            10 * UNIT,
            Destination::Stable {
                to: wallet(),
                coin: 0,
            },
            1,
        );

        assert_eq!(NextMessage::<T>::get(BRIDGE), tail + 1);
        Ok(())
    }

    /// tUSD for an alpha token: a swap, a stake at the subnet's index hotkey, the vault's
    /// shares and a message.
    #[benchmark]
    fn bridge_out_for_alpha() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        let netuid = market::<T>(&gateway, 0)?;
        let caller: T::AccountId = account("caller", 0, 0);
        CurrencyOf::<T>::set_balance(&caller, TaoBalance::from(100 * UNIT));
        pallet_tusd::Pallet::<T>::mint(BRIDGE, &caller, TusdBalance::from(100_000 * UNIT))?;
        let tail = NextMessage::<T>::get(BRIDGE);

        #[extrinsic_call]
        bridge_out(
            RawOrigin::Signed(caller),
            BRIDGE,
            NativeAsset::Tusd,
            4_000 * UNIT,
            Destination::Alpha {
                netuid,
                to: wallet(),
            },
            1,
        );

        assert!(AlphaSupply::<T>::get(netuid, BRIDGE) > 0);
        assert_eq!(NextMessage::<T>::get(BRIDGE), tail + 1);
        Ok(())
    }

    #[benchmark]
    fn set_guardian() -> Result<(), BenchmarkError> {
        let guardian: T::AccountId = account("guardian", 0, 0);

        #[extrinsic_call]
        _(admin::<T>()? as T::RuntimeOrigin, Some(guardian.clone()));

        assert_eq!(Guardian::<T>::get(), Some(guardian));
        Ok(())
    }

    #[benchmark]
    fn set_paused() -> Result<(), BenchmarkError> {
        #[extrinsic_call]
        _(admin::<T>()? as T::RuntimeOrigin, true);

        assert!(Paused::<T>::get());
        Ok(())
    }

    #[benchmark]
    fn register_token() -> Result<(), BenchmarkError> {
        rails::<T>()?;

        #[extrinsic_call]
        _(
            admin::<T>()? as T::RuntimeOrigin,
            BRIDGE,
            SpokeAsset::Stable,
            wallet(),
        );

        assert!(Tokens::<T>::contains_key(BRIDGE, SpokeAsset::Stable));
        Ok(())
    }

    #[benchmark]
    fn set_tao_cap() -> Result<(), BenchmarkError> {
        #[extrinsic_call]
        _(
            admin::<T>()? as T::RuntimeOrigin,
            BRIDGE,
            TaoBalance::from(UNIT),
        );

        assert_eq!(TaoCap::<T>::get(BRIDGE), TaoBalance::from(UNIT));
        Ok(())
    }

    #[benchmark]
    fn open_market() -> Result<(), BenchmarkError> {
        let netuid = T::Staking::benchmark_subnet(0);

        #[extrinsic_call]
        _(
            admin::<T>()? as T::RuntimeOrigin,
            netuid,
            AlphaBalance::from(UNIT),
        );

        assert!(Markets::<T>::contains_key(netuid));
        Ok(())
    }

    #[benchmark]
    fn list_market() -> Result<(), BenchmarkError> {
        rails::<T>()?;
        let netuid = NetUid::from(1);
        Markets::<T>::insert(
            netuid,
            Market {
                generation: 0,
                shares: 0,
                cap: AlphaBalance::from(UNIT),
            },
        );

        #[extrinsic_call]
        _(admin::<T>()? as T::RuntimeOrigin, netuid, BRIDGE, wallet());

        assert!(Tokens::<T>::contains_key(BRIDGE, SpokeAsset::Alpha(netuid)));
        Ok(())
    }

    #[benchmark]
    fn set_market_cap() -> Result<(), BenchmarkError> {
        let netuid = NetUid::from(1);
        Markets::<T>::insert(
            netuid,
            Market {
                generation: 0,
                shares: 0,
                cap: AlphaBalance::from(UNIT),
            },
        );

        #[extrinsic_call]
        _(
            admin::<T>()? as T::RuntimeOrigin,
            netuid,
            AlphaBalance::from(2 * UNIT),
        );

        assert_eq!(
            Markets::<T>::get(netuid).map(|market| market.cap),
            Some(AlphaBalance::from(2 * UNIT))
        );
        Ok(())
    }

    #[benchmark]
    fn skip_order() -> Result<(), BenchmarkError> {
        rails::<T>()?;
        let nonce = NextOrder::<T>::get(BRIDGE);

        #[extrinsic_call]
        _(admin::<T>()? as T::RuntimeOrigin, BRIDGE, nonce);

        assert_eq!(NextOrder::<T>::get(BRIDGE), nonce + 1);
        Ok(())
    }

    #[benchmark]
    fn set_max_order_slots() -> Result<(), BenchmarkError> {
        rails::<T>()?;

        #[extrinsic_call]
        _(admin::<T>()? as T::RuntimeOrigin, BRIDGE, ORDER_SLOTS + 1);

        assert_eq!(MaxOrderSlots::<T>::get(BRIDGE), ORDER_SLOTS + 1);
        Ok(())
    }

    #[benchmark]
    fn grant_slots() -> Result<(), BenchmarkError> {
        rails::<T>()?;
        // The portal has used all its slots for orders that needed no payment.
        let taken = OrderLimit::<T>::get(BRIDGE);
        NextOrder::<T>::insert(BRIDGE, taken);
        let caller: T::AccountId = account("caller", 0, 0);

        #[extrinsic_call]
        _(RawOrigin::Signed(caller), BRIDGE);

        assert_eq!(Pallet::<T>::order_slots(BRIDGE), u64::from(ORDER_SLOTS));
        assert_eq!(
            Outbox::<T>::get(BRIDGE, 0).map(|record| record.message),
            Some(Message::OrderLimit {
                limit: taken.saturating_add(u64::from(ORDER_SLOTS))
            })
        );
        Ok(())
    }

    /// Whether the last message in the queue of every portal of the benchmarks' chain is
    /// one that `is` accepts.
    fn every_portal_was_told<T: Config>(is: impl Fn(&Message) -> bool) -> bool {
        let portals = ChainPortals::<T>::get(CHAIN);
        portals.len() == MAX_CHAIN_PORTALS as usize
            && portals.iter().all(|bridge| {
                NextMessage::<T>::get(bridge)
                    .checked_sub(1)
                    .and_then(|nonce| Outbox::<T>::get(bridge, nonce))
                    .is_some_and(|record| is(&record.message))
            })
    }

    /// New limits for a chain with as many portals as the hub serves: a message for each.
    #[benchmark]
    fn set_bridge_limits() -> Result<(), BenchmarkError> {
        rails::<T>()?;
        let limits = ChainLimits::PHASE_ONE;
        let version = LimitsVersion::<T>::get(CHAIN) + 1;

        #[extrinsic_call]
        _(admin::<T>()? as T::RuntimeOrigin, CHAIN, limits);

        assert_eq!(BridgeLimits::<T>::get(CHAIN), limits);
        assert_eq!(LimitsVersion::<T>::get(CHAIN), version);
        assert!(every_portal_was_told::<T>(|message| {
            *message == Message::Limits { version, limits }
        }));
        Ok(())
    }

    /// A rate of its own for one subnet, likewise.
    #[benchmark]
    fn set_bridge_netuid_limit() -> Result<(), BenchmarkError> {
        rails::<T>()?;
        let netuid = NetUid::from(1);
        let hourly = Some(TusdBalance::from(UNIT));
        let version = LimitsVersion::<T>::get(CHAIN) + 1;

        #[extrinsic_call]
        _(admin::<T>()? as T::RuntimeOrigin, CHAIN, netuid, hourly);

        assert_eq!(NetuidLimits::<T>::get(CHAIN, netuid), hourly);
        assert!(every_portal_was_told::<T>(|message| {
            *message
                == Message::NetuidLimit {
                    version,
                    netuid,
                    hourly,
                }
        }));
        Ok(())
    }

    /// The limits again for one portal: the rate of a subnet that has its own.
    #[benchmark]
    fn send_bridge_limits() -> Result<(), BenchmarkError> {
        rails::<T>()?;
        let netuid = NetUid::from(1);
        NetuidLimits::<T>::insert(CHAIN, netuid, TusdBalance::from(UNIT));
        LimitsVersion::<T>::insert(CHAIN, 7);

        #[extrinsic_call]
        _(admin::<T>()? as T::RuntimeOrigin, BRIDGE, Some(netuid));

        assert_eq!(
            Outbox::<T>::get(BRIDGE, 0).map(|record| record.message),
            Some(Message::NetuidLimit {
                version: 7,
                netuid,
                hourly: Some(TusdBalance::from(UNIT)),
            })
        );
        Ok(())
    }

    /// The reserved call: it fails for every caller, and that is all it does.
    #[benchmark]
    fn bridge_lock_gamma() {
        let caller: T::AccountId = account("caller", 0, 0);
        let origin: T::RuntimeOrigin = RawOrigin::Signed(caller.clone()).into();
        let result;

        #[block]
        {
            result = Pallet::<T>::bridge_lock_gamma(
                origin,
                caller,
                NetUid::from(1),
                CHAIN,
                BridgeRecipient::Evm(wallet()),
                GammaBalance::from(UNIT),
            );
        }

        assert_eq!(result, Err(Error::<T>::LockAndMintDisabled.into()));
    }

    /// The stablecoin for shares of a basket: a mint, a swap, a stake on root at each of
    /// the basket's eight validators, a message and a receipt.
    #[benchmark]
    fn execute_stable_for_basket() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        basket::<T>(&gateway)?;
        let order = order::<T>(
            SpokeAsset::Stable,
            40_000 * UNIT,
            Destination::Basket {
                basket: BASKET,
                to: wallet(),
            },
            1,
        );
        let nonce = order.nonce;

        #[block]
        {
            Pallet::<T>::settle_order(BRIDGE, &order)?;
        }

        assert!(settled::<T>(nonce));
        assert!(every_validator_holds_stake::<T>());
        Ok(())
    }

    /// Shares of a basket for the stablecoin: an unstake on root at each of the
    /// basket's eight validators, a swap, a burn at the bridge and a message.
    #[benchmark]
    fn execute_basket_for_stable() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        let shares = basket_with_supply::<T>(&gateway)?;
        let stakes = Pallet::<T>::basket_stakes(BASKET);
        let order = order::<T>(
            SpokeAsset::Basket(BASKET),
            shares / 2,
            Destination::Stable {
                to: wallet(),
                coin: 0,
            },
            1,
        );
        let nonce = order.nonce;

        #[block]
        {
            Pallet::<T>::settle_order(BRIDGE, &order)?;
        }

        assert!(settled::<T>(nonce));
        // Every validator gave a part.
        let left = Pallet::<T>::basket_stakes(BASKET);
        assert!(
            left.iter()
                .zip(&stakes)
                .all(|(now, before)| now.1 < before.1)
        );
        Ok(())
    }

    /// The walk opens the basket of a root validator: its identity, the symbols in use,
    /// the account of the basket and the basket. The walk adds what it reads of root.
    #[benchmark]
    fn open_basket() -> Result<(), BenchmarkError> {
        let validator = T::Staking::benchmark_root_validator(0);
        let rules = BasketRulesOf::<T>::get();
        let opened;

        #[block]
        {
            opened = Pallet::<T>::open_validator_basket(&validator, &rules);
        }

        let basket = opened.ok_or(BenchmarkError::Stop("no basket opened"))?;
        assert!(Baskets::<T>::contains_key(basket));
        assert_eq!(ValidatorBaskets::<T>::get(&validator), Some(basket));
        Ok(())
    }

    #[benchmark]
    fn set_basket_cap() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        basket::<T>(&gateway)?;

        #[extrinsic_call]
        _(
            admin::<T>()? as T::RuntimeOrigin,
            BASKET,
            TaoBalance::from(7 * UNIT),
        );

        let cap = Baskets::<T>::get(BASKET).map(|basket| basket.cap);
        assert_eq!(cap, Some(TaoBalance::from(7 * UNIT)));
        Ok(())
    }

    /// The token of a basket on a bridge: a registry entry and a message.
    #[benchmark]
    fn list_basket() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        open::<T>(TaoBalance::from(UNIT))?;
        flush::<T>(&gateway)?;

        #[extrinsic_call]
        _(admin::<T>()? as T::RuntimeOrigin, BASKET, BRIDGE, wallet());

        assert!(Tokens::<T>::contains_key(
            BRIDGE,
            SpokeAsset::Basket(BASKET)
        ));
        Ok(())
    }

    /// A rebalance at its worst: the first of eight validators has a weight of zero, so it
    /// leaves, and its stake moves to each of the seven others.
    #[benchmark]
    fn rebalance_basket() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        basket_with_supply::<T>(&gateway)?;
        let period = T::BasketPeriod::get();
        Baskets::<T>::mutate(BASKET, |basket| {
            if let Some(basket) = basket {
                basket.validators = validators::<T>(Permill::zero());
                basket.rebalanced_at = 0;
            }
        });
        frame_system::Pallet::<T>::set_block_number(period.saturating_add(1).into());
        let caller: T::AccountId = account("caller", 0, 0);

        #[extrinsic_call]
        _(RawOrigin::Signed(caller), BASKET);

        // The first validator is gone, and its stake is at the others.
        let left = Baskets::<T>::get(BASKET).map(|basket| basket.validators.len());
        assert_eq!(left, Some(MAX_BASKET_VALIDATORS as usize - 1));
        Ok(())
    }

    /// What the hub does around a claim: the basket, its lock and an event. The claim
    /// has its own weight, which the call adds.
    #[benchmark]
    fn harvest_basket() -> Result<(), BenchmarkError> {
        let gateway = rails::<T>()?;
        basket_with_supply::<T>(&gateway)?;
        let validator = T::Staking::benchmark_root_validator(0);
        let caller: T::AccountId = account("caller", 0, 0);

        #[extrinsic_call]
        _(RawOrigin::Signed(caller), BASKET, validator);

        Ok(())
    }

    impl_benchmark_test_suite!(Pallet, crate::mock::new_test_ext(), crate::mock::Test);
}
