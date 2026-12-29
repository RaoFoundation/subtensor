//! The canonical rails on the production runtime: its real weights, accounts and
//! origins. Orders arrive as bridge validators attest them.

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]
#![allow(clippy::arithmetic_side_effects)]
#![allow(clippy::indexing_slicing)]

use frame_support::{
    BoundedVec, assert_noop, assert_ok,
    dispatch::{DispatchClass, GetDispatchInfo},
    traits::PalletInfoAccess,
};
use node_subtensor_runtime::{
    Balances, BuildStorage, EXISTENTIAL_DEPOSIT, LiquidityBook, Rails, Runtime, RuntimeEvent,
    RuntimeGenesisConfig, RuntimeOrigin, SubtensorModule, System, Tusd,
};
use pallet_evm::GasWeightMapping;
use pallet_rails::{
    Attestation, Constituent, Destination, Message, Order, Outcome, SpokeAsset, WeightInfo,
    transport, wire,
};
use sp_core::{H160, H256};
use sp_runtime::{DispatchError, Permill};
use substrate_fixed::types::{I96F32, U64F64};
#[cfg(feature = "runtime-benchmarks")]
use subtensor_runtime_common::rails::RailsStaking;
use subtensor_runtime_common::{
    AlphaBalance, GammaBalance, NetUid, TaoBalance, TusdBalance,
    rails::{
        BASKET_MAX_STAKING_HOTKEYS, ChainLimits, OriginChain, Payer, SpenderKind, StableAsset,
    },
};
use subtensor_swap_interface::SwapHandler;

type AccountId = <Runtime as frame_system::Config>::AccountId;

const UNIT: u64 = 1_000_000_000;
const BASE: u32 = 8453;
const BASE_CHAIN: OriginChain = OriginChain::Evm(8453);
const NETUID: u16 = 1;
/// A quarter of what a block has, in gas: the most that the attestation of an order may
/// declare. An attestation is weighed for the heaviest order.
const GAS_LIMIT: u64 = 18_750_000;

fn portal() -> H256 {
    H256::repeat_byte(0xB0)
}

/// The bridge key of the one bridge validator of these tests.
fn bridge_key() -> libsecp256k1::SecretKey {
    libsecp256k1::SecretKey::parse(&[0x42; 32]).unwrap()
}

fn bridge_validator() -> H160 {
    let public = libsecp256k1::PublicKey::from_secret_key(&bridge_key()).serialize();
    transport::address_of_uncompressed(public[1..].try_into().unwrap())
}

fn sign(digest: &[u8; 32]) -> [u8; 65] {
    let (signature, recovery) =
        libsecp256k1::sign(&libsecp256k1::Message::parse(digest), &bridge_key());
    let mut bytes = [0u8; 65];
    bytes[..64].copy_from_slice(&signature.serialize());
    bytes[64] = recovery.serialize() + 27;
    bytes
}

/// The validator attests `attestation` in an unsigned transaction.
fn attest(attestation: Attestation) -> frame_support::dispatch::DispatchResultWithPostInfo {
    let domain = node_subtensor_runtime::RailsHubDomain::get();
    let signature = sign(&transport::attestation_digest(
        domain,
        Rails::genesis_hash(),
        &attestation,
    ));
    Rails::attest(RuntimeOrigin::none(), attestation, signature)
}

fn wallet() -> H160 {
    H160::repeat_byte(0xBB)
}

/// The payer that `address` is on Base.
fn on_base(address: H160) -> Payer<AccountId> {
    Payer::Evm {
        chain_id: 8453,
        address,
    }
}

fn account(seed: u8) -> AccountId {
    AccountId::from([seed; 32])
}

fn fund(who: &AccountId, tao: u64) {
    let tao = TaoBalance::from(tao);
    let credit = SubtensorModule::mint_tao(tao);
    let _ = SubtensorModule::spend_tao(who, credit, tao).unwrap();
}

/// The production runtime with the rails set up as governance would: a bridge to Base, a
/// bridge validator, a subnet whose service takes credits, a pool with a price history, canonical
/// TAO and a market.
fn rails_ext() -> sp_io::TestExternalities {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .unwrap()
        .into();
    ext.execute_with(|| {
        System::set_block_number(1);
        // Written directly: setting it through the pallet also checks the Aura slot.
        pallet_timestamp::Now::<Runtime>::put(1_000_000u64);
        assert_ok!(Tusd::set_bridge(
            RuntimeOrigin::root(),
            BASE,
            pallet_tusd::BridgeRoute {
                origin: OriginChain::Evm(8453),
                domain: BASE,
                portal: portal(),
                asset: StableAsset::Usdc,
            },
            TusdBalance::from(u64::MAX / 4),
            TusdBalance::from(u64::MAX / 4),
            1,
        ));
        assert_ok!(Tusd::set_bridge_enabled(RuntimeOrigin::root(), BASE, true));
        // Limits that these tests do not reach, unless they set their own: the pool below
        // is funded through the bridge. The hub does not serve the bridge yet, so the
        // change queues no message.
        assert_ok!(Rails::set_bridge_limits(
            RuntimeOrigin::root(),
            BASE_CHAIN,
            limits(u64::MAX / 4 / UNIT, 1_000_000, 1_000_000, 1_000_000)
        ));
        // One bridge validator, whose word is enough, and the hub serves Base.
        assert_ok!(Rails::add_bridge_authority(
            RuntimeOrigin::root(),
            bridge_validator()
        ));
        pallet_rails::ChainPortals::<Runtime>::mutate(BASE_CHAIN, |portals| {
            portals
                .try_push(BASE)
                .expect("a chain has room for one portal")
        });
        assert_ok!(Rails::set_max_order_slots(RuntimeOrigin::root(), BASE, 0));

        let netuid = NetUid::from(NETUID);
        SubtensorModule::init_new_network(netuid, 100);
        pallet_subtensor::SubtokenEnabled::<Runtime>::insert(netuid, true);
        pallet_subtensor::FirstEmissionBlockNumber::<Runtime>::insert(netuid, 0);
        pallet_subtensor::SubnetTAO::<Runtime>::insert(netuid, TaoBalance::from(10_000 * UNIT));
        pallet_subtensor::SubnetAlphaIn::<Runtime>::insert(
            netuid,
            AlphaBalance::from(20_000 * UNIT),
        );
        fund(
            &SubtensorModule::get_subnet_account_id(netuid).unwrap(),
            10_000 * UNIT,
        );
        pallet_subtensor::GammaEnabled::<Runtime>::put(true);
        pallet_subtensor::SubnetGammaEnabled::<Runtime>::insert(netuid, true);
        pallet_subtensor::TaoUsdPriceOracle::<Runtime>::put(account(0x0C));
        assert_ok!(SubtensorModule::feed_tao_usd_price(
            RuntimeOrigin::signed(account(0x0C)),
            400 * UNIT
        ));
        pallet_subtensor::SubnetGammaPrice::<Runtime>::insert(
            netuid,
            <pallet_subtensor_swap::Pallet<Runtime> as SwapHandler>::current_alpha_price(netuid),
        );
        pallet_subtensor::Services::<Runtime>::insert(
            netuid,
            account(0x5E),
            pallet_subtensor::ServiceInfo {
                url: BoundedVec::truncate_from(b"https://service.example".to_vec()),
            },
        );

        assert_ok!(LiquidityBook::set_enabled(RuntimeOrigin::root(), true));
        fund(&account(0x11), 100_001 * UNIT);
        assert_ok!(Tusd::mint(BASE, &account(0x11), (40_000_000 * UNIT).into()));
        // The first deposit opens the pool at the oracle's price: 100,000 TAO over 64 bins
        // above it, 40 million tUSD over 64 bins below.
        let active = pallet_liquidity_book::math::id_of(
            pallet_liquidity_book::math::to_internal(400 * UNIT).unwrap(),
            <Runtime as pallet_liquidity_book::Config>::BinStep::get(),
        )
        .unwrap();
        let side = |above: bool| {
            (1..=64u32)
                .map(|i| pallet_liquidity_book::BinDeposit {
                    id: if above { active + i } else { active - i },
                    tao: if above { 100_000 * UNIT / 64 } else { 0 }.into(),
                    tusd: if above { 0 } else { 40_000_000 * UNIT / 64 }.into(),
                })
                .collect::<Vec<_>>()
                .try_into()
                .unwrap()
        };
        for above in [true, false] {
            assert_ok!(LiquidityBook::add_liquidity(
                RuntimeOrigin::signed(account(0x11)),
                side(above),
                active,
                0
            ));
        }
        // Two periods of price history.
        let period = <Runtime as pallet_liquidity_book::Config>::TwapPeriod::get();
        System::set_block_number(1 + 2 * period);
        assert_ok!(SubtensorModule::feed_tao_usd_price(
            RuntimeOrigin::signed(account(0x0C)),
            400 * UNIT
        ));

        assert_ok!(Rails::register_token(
            RuntimeOrigin::root(),
            BASE,
            SpokeAsset::Tao,
            H160::repeat_byte(0x7A)
        ));
        assert_ok!(Rails::set_tao_cap(
            RuntimeOrigin::root(),
            BASE,
            (1_000 * UNIT).into()
        ));
        assert_ok!(Rails::open_market(
            RuntimeOrigin::root(),
            netuid,
            (1_000_000 * UNIT).into()
        ));
        assert_ok!(Rails::list_market(
            RuntimeOrigin::root(),
            netuid,
            BASE,
            H160::repeat_byte(0x64)
        ));
    });
    ext
}

/// Limits in whole dollars.
fn limits(escrow_cap: u64, per_message: u64, chain_hourly: u64, netuid_hourly: u64) -> ChainLimits {
    ChainLimits {
        escrow_cap: (escrow_cap * UNIT).into(),
        per_message: (per_message * UNIT).into(),
        chain_hourly: (chain_hourly * UNIT).into(),
        netuid_hourly: (netuid_hourly * UNIT).into(),
        min_deposit: 0.into(),
        basket_hourly: (1_000_000 * UNIT).into(),
        basket_cap: (1_000_000 * UNIT).into(),
    }
}

fn order(nonce: u64, amount: u64, destination: Destination<AccountId>) -> Order<AccountId> {
    Order {
        nonce,
        payer: H160::repeat_byte(0xAA),
        source: SpokeAsset::Stable,
        coin: 0,
        amount,
        destination,
        min_out: 0,
        deadline: u64::MAX,
    }
}

/// The bridge validator attests `order` from Base, and the hub settles it. Returns the
/// status of its receipt (1 settled, 2 refunded, 3 rejected, 4 skipped), the amount
/// delivered, and the weight that the attestation declares, in gas.
fn deliver(order: &Order<AccountId>) -> (u8, u64, u64) {
    let body = wire::encode_order(order).try_into().expect("an order fits");
    let info = attest(Attestation::Order {
        bridge: BASE,
        nonce: order.nonce,
        body,
    })
    .expect("the attestation is taken");
    let weight = info.actual_weight.unwrap_or_else(Rails::attest_weight);
    let (status, amount_out) = match pallet_rails::Receipts::<Runtime>::get(BASE, order.nonce)
        .expect("the order has a receipt")
        .outcome
    {
        Outcome::Settled { amount_out } => (1, amount_out),
        Outcome::Refunded { .. } => (2, 0),
        Outcome::Rejected { .. } => (3, 0),
        Outcome::Skipped => (4, 0),
    };
    let gas = <Runtime as pallet_evm::Config>::GasWeightMapping::weight_to_gas(weight);
    (status, amount_out, gas)
}

#[test]
fn the_rails_pallets_keep_their_indices() {
    assert_eq!(<Tusd as PalletInfoAccess>::index(), 37);
    assert_eq!(<LiquidityBook as PalletInfoAccess>::index(), 38);
    assert_eq!(<Rails as PalletInfoAccess>::index(), 39);
}

#[test]
fn the_hub_keeps_its_funds_in_separate_accounts() {
    let accounts = [
        Rails::hub_account(),
        Rails::reserve_account(),
        Rails::treasury_account(),
        Rails::alpha_vault(),
        Rails::hook_account(),
        Rails::tao_vault(),
        Rails::tao_hotkey(),
        LiquidityBook::account_id(),
        SubtensorModule::index_hotkey(NetUid::from(1)),
    ];
    for (position, account) in accounts.iter().enumerate() {
        assert!(!accounts[position + 1..].contains(account));
    }
}

/// The runtime's chains start with a fee of 10 basis points on each leg of a round trip
/// through tUSD, and the hub keeps it for the treasury of the rails.
#[test]
fn a_deposit_for_tusd_pays_the_default_fee_to_the_treasury() {
    rails_ext().execute_with(|| {
        assert_eq!(pallet_rails::TusdFee::<Runtime>::get(BASE_CHAIN), 10);
        assert!(subtensor_runtime_common::rails::is_hub_account(
            &Rails::treasury_account()
        ));
        let alice = account(7);
        let before = u64::from(Tusd::balance(&Rails::treasury_account()));
        let deposit = order(
            pallet_rails::NextOrder::<Runtime>::get(BASE),
            1_000 * UNIT,
            Destination::NativeTusd { to: alice.clone() },
        );
        let (status, amount_out, _) = deliver(&deposit);
        assert_eq!((status, amount_out), (1, 999 * UNIT));
        assert_eq!(u64::from(Tusd::balance(&alice)), 999 * UNIT);
        assert_eq!(
            u64::from(Tusd::balance(&Rails::treasury_account())),
            before + UNIT
        );
    });
}

#[test]
fn an_order_for_alpha_tokens_settles_within_the_gas_limit() {
    rails_ext().execute_with(|| {
        let netuid = NetUid::from(NETUID);
        let (status, shares, gas) = deliver(&order(
            0,
            4_000 * UNIT,
            Destination::Alpha {
                netuid,
                to: wallet(),
            },
        ));

        assert_eq!(status, 1);
        assert!(shares > 9 * UNIT, "{shares}");
        // The vault holds the alpha at the subnet's index hotkey.
        assert_eq!(
            u64::from(SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                &SubtensorModule::index_hotkey(netuid),
                &Rails::alpha_vault(),
                netuid,
            )),
            shares
        );
        assert!(gas < GAS_LIMIT, "{gas}");
        assert_ok!(Rails::do_try_state());
        assert_ok!(LiquidityBook::do_try_state());
        assert_ok!(Tusd::do_try_state());
    });
}

#[test]
fn an_order_for_credits_spends_gamma_for_the_address() {
    rails_ext().execute_with(|| {
        let netuid = NetUid::from(NETUID);
        let (status, gamma, gas) = deliver(&order(
            0,
            100 * UNIT,
            Destination::Credits {
                netuid,
                service: account(0x5E),
                beneficiary: wallet(),
            },
        ));

        assert_eq!(status, 1);
        // A hundred dollars buy a little less than a hundred dollars of credit.
        assert!(gamma > 99 * UNIT && gamma < 100 * UNIT, "{gamma}");
        assert_eq!(
            u64::from(pallet_subtensor::GammaSpentByPayer::<Runtime>::get((
                netuid,
                account(0x5E),
                on_base(wallet()),
            ))),
            gamma
        );
        assert!(gas < GAS_LIMIT, "{gas}");
        assert_ok!(Rails::do_try_state());
    });
}

/// A deposit of the stablecoin for credits at the service, for the wallet.
fn credits() -> Destination<AccountId> {
    Destination::Credits {
        netuid: NetUid::from(NETUID),
        service: account(0x5E),
        beneficiary: wallet(),
    }
}

/// What the wallet has spent at the service, by the payer total of the staking pallet.
fn credit() -> u64 {
    pallet_subtensor::GammaSpentByPayer::<Runtime>::get((
        NetUid::from(NETUID),
        account(0x5E),
        on_base(wallet()),
    ))
    .into()
}

/// The validator signs every message that waits for Base, a relayer delivers each, and
/// the validator attests the deliveries. Returns the messages.
fn send_what_waits() -> Vec<Message> {
    let domain = node_subtensor_runtime::RailsHubDomain::get();
    let mut waiting: Vec<_> = pallet_rails::Outbox::<Runtime>::iter_prefix(BASE).collect();
    waiting.sort_by_key(|(nonce, _)| *nonce);
    let mut sent = Vec::new();
    for (nonce, record) in waiting {
        let checkpoint = sign(&transport::checkpoint_digest(
            domain,
            Rails::hook_id(),
            record.root,
            record.leaf,
            record.id,
        ));
        assert_ok!(attest(Attestation::Signature {
            bridge: BASE,
            nonce,
            signature: checkpoint,
        }));
        assert_eq!(Rails::relayable(BASE).len(), 1);
        assert_ok!(attest(Attestation::Delivered {
            bridge: BASE,
            nonce
        }));
        sent.push(record.message);
    }
    sent
}

/// Whether any gamma rests on the subnet: in a deposit at a hotkey, or as a balance.
fn gamma_rests() -> bool {
    let netuid = NetUid::from(NETUID);
    pallet_subtensor::GammaDeposits::<Runtime>::iter_prefix(netuid)
        .next()
        .is_some()
        || pallet_subtensor::GammaBalances::<Runtime>::iter_prefix(netuid)
            .next()
            .is_some()
}

#[test]
fn a_deposit_becomes_credit_for_the_address_in_one_dispatch() {
    rails_ext().execute_with(|| {
        let netuid = NetUid::from(NETUID);
        send_what_waits();
        let locked = pallet_tusd::BridgeOutstanding::<Runtime>::get(BASE);
        let issuance = pallet_tusd::TotalIssuance::<Runtime>::get();
        let pool = LiquidityBook::reserves();
        let alpha_burned = pallet_alpha_assets::AlphaBurned::<Runtime>::get(netuid);
        System::reset_events();

        // One call of the gateway to the precompile, as the transport's delivery makes it.
        let (status, gamma, gas) = deliver(&order(0, 100 * UNIT, credits()));

        assert_eq!(status, 1);
        assert!(gas < GAS_LIMIT, "{gas}");
        // The bridge minted tUSD one for one, and the pool holds all of it.
        assert_eq!(
            pallet_tusd::BridgeOutstanding::<Runtime>::get(BASE),
            locked + TusdBalance::from(100 * UNIT)
        );
        assert_eq!(
            pallet_tusd::TotalIssuance::<Runtime>::get(),
            issuance + TusdBalance::from(100 * UNIT)
        );
        let after = LiquidityBook::reserves();
        assert_eq!(after.tusd, pool.tusd + 100 * UNIT);
        // The pool paid TAO, which bought alpha of the subnet, and that alpha was burned.
        assert!(after.tao < pool.tao);
        assert!(pallet_alpha_assets::AlphaBurned::<Runtime>::get(netuid) > alpha_burned);
        // Its gamma was spent at the service for the address at once: a little less than
        // a hundred dollars, after the pool's fee and the price impact.
        assert!(gamma > 99 * UNIT && gamma < 100 * UNIT, "{gamma}");
        assert_eq!(credit(), gamma);
        let spends: Vec<_> = System::events()
            .into_iter()
            .filter_map(|record| match record.event {
                RuntimeEvent::SubtensorModule(pallet_subtensor::Event::GammaSpentV2 {
                    netuid,
                    service,
                    payer,
                    origin_chain,
                    spender_kind,
                    amount,
                    origin_nonce,
                }) => Some((
                    netuid,
                    service,
                    payer,
                    origin_chain,
                    spender_kind,
                    amount,
                    origin_nonce,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            spends,
            vec![(
                netuid,
                account(0x5E),
                on_base(wallet()),
                BASE_CHAIN,
                SpenderKind::Bridge { chain: BASE_CHAIN },
                GammaBalance::from(gamma),
                Some(0),
            )]
        );

        // Nothing rests on the way: no gamma in a deposit or as a balance, no tUSD and no
        // TAO in the hub's account, and no tUSD at the subnet's vault.
        assert!(!gamma_rests());
        assert_eq!(Tusd::balance(&Rails::hub_account()), TusdBalance::from(0));
        assert_eq!(
            Balances::free_balance(Rails::hub_account()),
            TaoBalance::from(0)
        );
        assert_eq!(Tusd::balance(&Rails::alpha_vault()), TusdBalance::from(0));
        // Credits pay nothing on the spoke: the hub queues no message.
        assert!(
            pallet_rails::Outbox::<Runtime>::iter_prefix(BASE)
                .next()
                .is_none()
        );
        assert_ok!(Rails::do_try_state());
        assert_ok!(LiquidityBook::do_try_state());
        assert_ok!(Tusd::do_try_state());
    });
}

#[test]
fn a_deposit_that_cannot_become_credit_changes_nothing_and_is_refunded() {
    rails_ext().execute_with(|| {
        send_what_waits();
        let locked = pallet_tusd::BridgeOutstanding::<Runtime>::get(BASE);
        let pool = LiquidityBook::reserves();
        // Delivers a deposit that the hub must refund for `error`, and checks that it left
        // nothing but the message that has the spoke release the stablecoin to the payer.
        let refused = |nonce: u64, order: Order<AccountId>, error: DispatchError| {
            let (status, out, _) = deliver(&order);
            assert_eq!((status, out), (2, 0), "order {nonce}");
            assert_eq!(
                pallet_rails::Receipts::<Runtime>::get(BASE, nonce)
                    .unwrap()
                    .outcome,
                pallet_rails::Outcome::Refunded { error },
                "order {nonce}"
            );
            assert_eq!(pallet_tusd::BridgeOutstanding::<Runtime>::get(BASE), locked);
            assert_eq!(LiquidityBook::reserves(), pool);
            assert_eq!(credit(), 0);
            assert!(!gamma_rests());
            assert_eq!(
                send_what_waits(),
                vec![Message::Credit {
                    asset: SpokeAsset::Stable,
                    to: order.payer,
                    amount: order.amount,
                    order: Some(nonce),
                    refund: true,
                    rate: 0,
                    order_limit: 0,
                    coin: 0,
                }]
            );
        };
        // The admin sets the limits of Base, and the portal's copy leaves the queue.
        let set_limits = |limits: ChainLimits| {
            assert_ok!(Rails::set_bridge_limits(
                RuntimeOrigin::root(),
                BASE_CHAIN,
                limits
            ));
            assert!(matches!(send_what_waits()[..], [Message::Limits { .. }]));
        };
        let wide = limits(u64::MAX / 4 / UNIT, 1_000_000, 1_000_000, 1_000_000);

        // Less credit than the payer accepts.
        let mut dear = order(0, 100 * UNIT, credits());
        dear.min_out = 100 * UNIT;
        refused(
            0,
            dear,
            pallet_rails::Error::<Runtime>::SlippageExceeded.into(),
        );

        // The deadline has passed: the clock reads 1,000 seconds.
        let mut late = order(1, 100 * UNIT, credits());
        late.deadline = 999;
        refused(1, late, pallet_rails::Error::<Runtime>::Expired.into());

        // The limits of the chain, as they are until the admin sets others. The portals
        // of this test's chain hold far more than 50,000 dollars for the pool, so the
        // escrow cap refuses every deposit.
        set_limits(ChainLimits::PHASE_ONE);
        refused(
            2,
            order(2, 100 * UNIT, credits()),
            pallet_rails::Error::<Runtime>::EscrowCapExceeded.into(),
        );
        // A wide escrow, and the limit of one message.
        set_limits(limits(u64::MAX / 4 / UNIT, 99, 1_000_000, 1_000_000));
        refused(
            3,
            order(3, 100 * UNIT, credits()),
            pallet_rails::Error::<Runtime>::AboveMessageLimit.into(),
        );
        // The hourly rate of the chain.
        set_limits(limits(u64::MAX / 4 / UNIT, 1_000_000, 99, 1_000_000));
        refused(
            4,
            order(4, 100 * UNIT, credits()),
            pallet_rails::Error::<Runtime>::RateLimited.into(),
        );
        // The hourly rate of the subnet.
        set_limits(limits(u64::MAX / 4 / UNIT, 1_000_000, 1_000_000, 99));
        refused(
            5,
            order(5, 100 * UNIT, credits()),
            pallet_rails::Error::<Runtime>::RateLimited.into(),
        );
        // The least of one deposit.
        set_limits(ChainLimits {
            min_deposit: (101 * UNIT).into(),
            ..wide
        });
        refused(
            6,
            order(6, 100 * UNIT, credits()),
            pallet_rails::Error::<Runtime>::BelowMinimumDeposit.into(),
        );
        set_limits(wide);

        // The guardian stopped the pool.
        let guardian = account(0x6D);
        assert_ok!(Rails::set_guardian(
            RuntimeOrigin::root(),
            Some(guardian.clone())
        ));
        let accumulator = pallet_liquidity_book::Accumulator::<Runtime>::get();
        assert_ok!(LiquidityBook::set_enabled(
            RuntimeOrigin::signed(guardian),
            false
        ));
        refused(
            7,
            order(7, 100 * UNIT, credits()),
            pallet_liquidity_book::Error::<Runtime>::PoolDisabled.into(),
        );
        // Enabled again, the pool's price over time starts anew: no credit is priced
        // until it is established. The test goes on with the history it had.
        assert_ok!(LiquidityBook::set_enabled(RuntimeOrigin::root(), true));
        assert_eq!(LiquidityBook::twap_price(), None);
        pallet_liquidity_book::Accumulator::<Runtime>::put(accumulator);

        // Gamma is switched off on the subnet.
        pallet_subtensor::SubnetGammaEnabled::<Runtime>::insert(NetUid::from(NETUID), false);
        refused(
            8,
            order(8, 100 * UNIT, credits()),
            pallet_subtensor::Error::<Runtime>::GammaDisabled.into(),
        );
        pallet_subtensor::SubnetGammaEnabled::<Runtime>::insert(NetUid::from(NETUID), true);

        // No such service on the subnet.
        refused(
            9,
            order(
                9,
                100 * UNIT,
                Destination::Credits {
                    netuid: NetUid::from(NETUID),
                    service: account(0x5F),
                    beneficiary: wallet(),
                },
            ),
            pallet_subtensor::Error::<Runtime>::ServiceDoesNotExist.into(),
        );

        // After all of them the next deposit becomes credit: nothing was left behind.
        let (status, gamma, _) = deliver(&order(10, 100 * UNIT, credits()));
        assert_eq!(status, 1);
        assert_eq!(credit(), gamma);
        assert_ok!(Rails::do_try_state());
        assert_ok!(LiquidityBook::do_try_state());
        assert_ok!(Tusd::do_try_state());
    });
}

#[test]
fn the_guardian_pauses_every_rail_and_cannot_resume_one() {
    rails_ext().execute_with(|| {
        let guardian = account(0x6D);
        // Until root names it, the guardian is nobody.
        assert_noop!(
            Rails::set_paused(RuntimeOrigin::signed(guardian.clone()), true),
            DispatchError::BadOrigin
        );
        assert_ok!(Rails::set_guardian(
            RuntimeOrigin::root(),
            Some(guardian.clone())
        ));
        let signed = || RuntimeOrigin::signed(guardian.clone());

        assert_ok!(Rails::set_paused(signed(), true));
        assert_ok!(LiquidityBook::set_enabled(signed(), false));
        assert_ok!(Tusd::set_bridge_enabled(signed(), BASE, false));

        assert_noop!(Rails::set_paused(signed(), false), DispatchError::BadOrigin);
        assert_noop!(
            LiquidityBook::set_enabled(signed(), true),
            DispatchError::BadOrigin
        );
        assert_noop!(
            Tusd::set_bridge_enabled(signed(), BASE, true),
            DispatchError::BadOrigin
        );
        // Nor can it do anything that only governance does.
        assert_noop!(
            Rails::add_bridge_authority(signed(), H160::repeat_byte(0x99)),
            DispatchError::BadOrigin
        );
        // Liquidity providers can still leave a paused pool.
        let bins: Vec<(u32, u128)> = pallet_liquidity_book::BinIds::<Runtime>::get()
            .iter()
            .filter(|id| **id > pallet_liquidity_book::ActiveId::<Runtime>::get())
            .take(64)
            .map(|id| {
                let shares = pallet_liquidity_book::Positions::<Runtime>::get(account(0x11), id);
                (*id, shares / 2)
            })
            .collect();
        assert_ok!(LiquidityBook::remove_liquidity(
            RuntimeOrigin::signed(account(0x11)),
            bins.try_into().unwrap(),
            0.into(),
            0.into()
        ));
        assert!(Balances::free_balance(account(0x11)) > TaoBalance::from(40_000 * UNIT));
    });
}

/// The basket of the tests below.
const BASKET: u16 = 1;

/// A validator of the root network.
fn root_validator(seed: u8) -> AccountId {
    if !SubtensorModule::if_subnet_exist(NetUid::ROOT) {
        SubtensorModule::init_new_network(NetUid::ROOT, 1);
    }
    pallet_subtensor::SubtokenEnabled::<Runtime>::insert(NetUid::ROOT, true);
    let hotkey = account(seed);
    let _ = SubtensorModule::create_account_if_non_existent(&account(0xC0), &hotkey);
    SubtensorModule::append_neuron(NetUid::ROOT, &hotkey, 1);
    hotkey
}

/// Opens [`BASKET`] with `validators` at equal weights, as the basket of the first, and
/// lists its token on Base. Each validator may hold all of the basket. The hub opens a
/// validator's basket with that validator alone; more make the orders heavier.
fn open_basket(validators: &[AccountId]) {
    let weight = Permill::from_rational(1u32, validators.len() as u32);
    let mut constituents: Vec<_> = validators
        .iter()
        .map(|validator| Constituent {
            validator: validator.clone(),
            weight,
            max_share: Permill::one(),
            max_stake: (1_000_000 * UNIT).into(),
        })
        .collect();
    // Weights add up to one: the first takes what the division left.
    let rest = Permill::one().deconstruct() - weight.deconstruct() * validators.len() as u32;
    constituents[0].weight = Permill::from_parts(weight.deconstruct() + rest);
    // The walk of the baskets opens none: the tests open their own.
    assert_ok!(Rails::set_basket_rules(
        RuntimeOrigin::root(),
        pallet_rails::BasketRules {
            automatic: false,
            ..Default::default()
        }
    ));
    assert_ok!(Rails::do_open_basket(
        BASKET,
        BoundedVec::truncate_from(b"Bittensor Validator Basket".to_vec()),
        BoundedVec::truncate_from(b"BETA".to_vec()),
        (1_000_000 * UNIT).into(),
        BoundedVec::truncate_from(constituents),
    ));
    pallet_rails::ValidatorBaskets::<Runtime>::insert(validators[0].clone(), BASKET);
    assert_ok!(Rails::list_basket(
        RuntimeOrigin::root(),
        BASKET,
        BASE,
        H160::repeat_byte(0xBE)
    ));
}

fn basket_staked() -> u64 {
    Rails::basket_stakes(BASKET)
        .into_iter()
        .map(|(_, stake)| u64::from(stake))
        .sum()
}

/// Anyone may stake on root at the hotkey of the TAO vault, and anyone may send its
/// harvest. A claim of the staking pallet uses up all that the vault earned, and leaves
/// the parts that are too small to sell to the hotkey's other stakers. So a harvest that
/// uses up what the vault earned brings the least for one, or it changes nothing.
#[test]
fn a_small_harvest_of_canonical_tao_leaves_nothing_to_other_stakers() {
    rails_ext().execute_with(|| {
        SubtensorModule::init_new_network(NetUid::ROOT, 1);
        pallet_subtensor::SubtokenEnabled::<Runtime>::insert(NetUid::ROOT, true);
        let vault = Rails::tao_vault();
        let hotkey = Rails::tao_hotkey();
        let (status, shares, _) =
            deliver(&order(0, 4_000 * UNIT, Destination::Tao { to: wallet() }));
        assert_eq!(status, 1);

        // Another account stakes nine times as much there.
        let other = account(0xB3);
        fund(&other, 1_000 * UNIT);
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(other.clone()),
            hotkey.clone(),
            NetUid::ROOT,
            (9 * shares).into()
        ));

        // Root dividends built the hotkey's fund: one position that a claim of the vault
        // can sell a part of, and three of which the vault's part is too small to sell.
        let escrow = SubtensorModule::get_beta_escrow_account_id();
        for (raw, tao) in [
            (NETUID, 10_000_000),
            (2, 900_000),
            (3, 900_000),
            (4, 900_000),
        ] {
            let netuid = NetUid::from(raw);
            if raw != NETUID {
                SubtensorModule::init_new_network(netuid, 100);
                pallet_subtensor::SubtokenEnabled::<Runtime>::insert(netuid, true);
                pallet_subtensor::FirstEmissionBlockNumber::<Runtime>::insert(netuid, 0);
                pallet_subtensor::SubnetTAO::<Runtime>::insert(
                    netuid,
                    TaoBalance::from(10_000 * UNIT),
                );
                pallet_subtensor::SubnetAlphaIn::<Runtime>::insert(
                    netuid,
                    AlphaBalance::from(20_000 * UNIT),
                );
                fund(
                    &SubtensorModule::get_subnet_account_id(netuid).unwrap(),
                    10_000 * UNIT,
                );
            }
            pallet_subtensor::SubnetFastMovingPrice::<Runtime>::insert(
                netuid,
                U64F64::saturating_from_num(0.5),
            );
            // An alpha is half a TAO.
            SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
                &hotkey,
                &escrow,
                netuid,
                (2 * tao).into(),
            );
        }
        pallet_subtensor::BasketShares::<Runtime>::insert(&hotkey, 10 * shares);
        pallet_subtensor::BasketRate::<Runtime>::insert(&hotkey, I96F32::saturating_from_num(1));
        let owed = || SubtensorModule::get_basket_owed_shares(&hotkey, &vault);
        let before = (owed(), Rails::tao_holdings());
        assert!(before.0.abs_diff(shares) <= 1);

        System::set_block_number(System::block_number() + pallet_rails::MIN_TAO_HARVEST_GAP);
        let harvest = || {
            Rails::harvest_tao(RuntimeOrigin::signed(account(0xB4)))
                .map(|_| ())
                .map_err(|failure| failure.error)
        };
        assert_eq!(
            harvest(),
            Err(pallet_rails::Error::<Runtime>::HarvestTooSmall.into())
        );
        assert_eq!((owed(), Rails::tao_holdings()), before);

        // Once the vault's part is worth the least, the harvest takes it.
        SubtensorModule::increase_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &escrow,
            NetUid::from(NETUID),
            (4 * UNIT).into(),
        );
        assert_ok!(harvest());
        assert_eq!(owed(), 0);
        let least: u64 = <Runtime as pallet_rails::Config>::MinHarvest::get().into();
        let (staked, idle) = Rails::tao_holdings();
        assert!(staked + idle >= before.1.0 + before.1.1 + least);
        assert_ok!(Rails::do_try_state());
    });
}

/// A validator basket on the production runtime, with the most validators that a basket
/// has: the stablecoin buys shares, the TAO is staked on root at every validator, and the
/// shares sell for TAO and for the stablecoin. Each order fits the gas limit.
#[test]
fn canonical_tao_is_staked_on_root_at_a_hotkey_registered_nowhere() {
    rails_ext().execute_with(|| {
        // Root, as on the chain: it exists and takes stake.
        SubtensorModule::init_new_network(NetUid::ROOT, 1);
        pallet_subtensor::SubtokenEnabled::<Runtime>::insert(NetUid::ROOT, true);
        let vault = Rails::tao_vault();
        let hotkey = Rails::tao_hotkey();
        // Both are off both curves: no key of a classical scheme signs for them.
        assert!(subtensor_hashed::mldsa::rejects_legacy_public_keys(&<[u8;
            32]>::from(
            vault.clone()
        )));
        assert!(subtensor_hashed::mldsa::rejects_legacy_public_keys(&<[u8;
            32]>::from(
            hotkey.clone()
        )));

        let (status, shares, gas) =
            deliver(&order(0, 4_000 * UNIT, Destination::Tao { to: wallet() }));
        assert_eq!(
            status,
            1,
            "{:?}",
            pallet_rails::Receipts::<Runtime>::get(BASE, 0)
        );
        assert!(gas < GAS_LIMIT, "{gas}");
        assert!(shares > 9 * UNIT && shares < 10 * UNIT, "{shares}");
        // Staked on root at the hotkey, which the vault owns and which is registered on no
        // network, root included. It takes nothing.
        let staked = u64::from(SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
            &hotkey,
            &vault,
            NetUid::ROOT,
        ));
        assert_eq!(staked, shares);
        assert_eq!(pallet_subtensor::Owner::<Runtime>::get(&hotkey), vault);
        assert!(!SubtensorModule::is_hotkey_registered_on_any_network(
            &hotkey
        ));
        assert_eq!(SubtensorModule::get_hotkey_take(&hotkey), 0);
        assert_eq!(Rails::tao_rate(), 1_000_000_000_000_000_000);
        assert!(SubtensorModule::account_rejects_staking_hotkey_growth(
            &vault
        ));

        // On the subnet's turn, the hotkey lends its weight to the subnet's leaders.
        SubtensorModule::refresh_tao_index(NetUid::from(NETUID));
        assert_eq!(
            pallet_subtensor::ChildKeys::<Runtime>::get(&hotkey, NetUid::from(NETUID)),
            pallet_subtensor::ChildKeys::<Runtime>::get(
                SubtensorModule::index_hotkey(NetUid::from(NETUID)),
                NetUid::from(NETUID)
            )
        );

        // Half the shares for TAO at an account on Bittensor: unstaked one for one.
        let seller = account(0xB1);
        let (status, paid, gas) = deliver(&Order {
            source: SpokeAsset::Tao,
            ..order(1, shares / 2, Destination::NativeTao { to: seller.clone() })
        });
        assert_eq!(status, 1);
        assert!(gas < GAS_LIMIT, "{gas}");
        assert!((shares / 2).abs_diff(paid) <= 1, "{paid}");
        assert_eq!(u64::from(Balances::free_balance(&seller)), paid);
        assert_eq!(
            pallet_rails::TaoShares::<Runtime>::get(),
            shares - shares / 2
        );

        // The last shares take all that the vault holds, and nothing stays staked.
        let (staked, idle) = Rails::tao_holdings();
        let last = account(0xB2);
        let (status, paid, _) = deliver(&Order {
            source: SpokeAsset::Tao,
            ..order(
                2,
                shares - shares / 2,
                Destination::NativeTao { to: last.clone() },
            )
        });
        assert_eq!(status, 1);
        assert_eq!(paid, staked + idle);
        assert_eq!(u64::from(Balances::free_balance(&last)), paid);
        assert_eq!(pallet_rails::TaoShares::<Runtime>::get(), 0);
        assert_eq!(Rails::tao_holdings(), (0, 0));
    });
}

#[test]
fn a_deposit_buys_a_validator_basket_and_its_shares_sell_within_the_gas_limit() {
    rails_ext().execute_with(|| {
        let validators: Vec<AccountId> = (0..8).map(|index| root_validator(0xD0 + index)).collect();
        open_basket(&validators);
        let vault = Rails::basket_account(BASKET);
        let to_basket = Destination::Basket {
            basket: BASKET,
            to: wallet(),
        };

        // 4,000 dollars: tUSD, then about 10 TAO in the pool, then stake on root.
        let (status, shares, gas) = deliver(&order(0, 4_000 * UNIT, to_basket.clone()));
        assert_eq!(status, 1);
        assert!(gas < GAS_LIMIT, "{gas}");
        assert!(shares > 9 * UNIT && shares < 10 * UNIT, "{shares}");
        // Root has no pool: the first share is one TAO. Staking kept the existential
        // deposit in the basket's account, once, and nothing else rests there.
        assert_eq!(basket_staked(), shares);
        assert_eq!(Rails::basket_rate(BASKET), Some(1_000_000_000_000_000_000));
        assert_eq!(Balances::free_balance(&vault), EXISTENTIAL_DEPOSIT.into());
        assert_eq!(u64::from(Rails::basket_idle(BASKET)), 0);
        // Every validator holds its eighth.
        for (validator, stake) in Rails::basket_stakes(BASKET) {
            assert!(
                u64::from(stake).abs_diff(shares / 8) < 1_000,
                "{validator:?}"
            );
            assert_eq!(
                u64::from(SubtensorModule::get_stake_for_hotkey_and_coldkey_on_subnet(
                    &validator,
                    &vault,
                    NetUid::ROOT,
                )),
                u64::from(stake)
            );
        }
        assert_eq!(
            pallet_rails::BasketSupply::<Runtime>::get(BASKET, BASE),
            shares
        );

        // A quarter of the shares for TAO at an account on Bittensor: one for one.
        let seller = account(0xB0);
        let sold = shares / 4;
        let (status, paid, gas) = deliver(&Order {
            source: SpokeAsset::Basket(BASKET),
            ..order(1, sold, Destination::NativeTao { to: seller.clone() })
        });
        assert_eq!(status, 1);
        assert!(gas < GAS_LIMIT, "{gas}");
        assert!(sold - paid <= 1, "{paid}");
        assert_eq!(u64::from(Balances::free_balance(&seller)), paid);
        assert_eq!(
            basket_staked() + u64::from(Rails::basket_idle(BASKET)),
            shares - paid
        );

        // A quarter for the stablecoin: the TAO is sold in the canonical pool.
        let (status, dollars, gas) = deliver(&Order {
            source: SpokeAsset::Basket(BASKET),
            ..order(
                2,
                sold,
                Destination::Stable {
                    to: wallet(),
                    coin: 0,
                },
            )
        });
        assert_eq!(status, 1);
        assert!(gas < GAS_LIMIT, "{gas}");
        assert!(dollars > 900 * UNIT && dollars < 1_000 * UNIT, "{dollars}");

        // A sale that asks for more than the shares are worth changes nothing, and the
        // shares return.
        let before = (
            basket_staked(),
            pallet_rails::Baskets::<Runtime>::get(BASKET),
        );
        let (status, ..) = deliver(&Order {
            source: SpokeAsset::Basket(BASKET),
            min_out: u64::MAX,
            ..order(
                3,
                sold,
                Destination::Stable {
                    to: wallet(),
                    coin: 0,
                },
            )
        });
        assert_eq!(status, 2);
        assert_eq!(
            (
                basket_staked(),
                pallet_rails::Baskets::<Runtime>::get(BASKET)
            ),
            before
        );
        assert!(matches!(
            send_what_waits().last(),
            Some(Message::Credit {
                asset: SpokeAsset::Basket(BASKET),
                refund: true,
                ..
            })
        ));

        // Each of a sale's eight unstakes reads the stake at every hotkey that the
        // basket's account stakes at: the eight validators. It can read them twice: an
        // unstake that leaves less than a nomination unstakes that rest too. The weight
        // of the order counts that list as it is, on top of the benchmarks.
        let hotkeys = pallet_subtensor::StakingHotkeys::<Runtime>::get(&vault).len() as u64;
        assert_eq!(hotkeys, 8);
        let one_unstake = hotkeys * pallet_subtensor::STAKING_HOTKEYS_WALK_READS_PER_ENTRY + 2;
        assert_eq!(
            Rails::unstake_walks(SpokeAsset::Basket(BASKET)),
            <Runtime as frame_system::Config>::DbWeight::get().reads(one_unstake * 16)
        );
        assert_eq!(
            Rails::unstake_walks(SpokeAsset::Stable),
            frame_support::weights::Weight::zero()
        );

        // Anyone harvests and rebalances. There is nothing to claim and nothing to move.
        assert_ok!(Rails::harvest_basket(
            RuntimeOrigin::signed(seller.clone()),
            BASKET,
            validators[0].clone()
        ));
        let period = <Runtime as pallet_rails::Config>::BasketPeriod::get();
        System::set_block_number(System::block_number() + period);
        assert_ok!(Rails::rebalance_basket(
            RuntimeOrigin::signed(seller),
            BASKET
        ));
        assert_ok!(Rails::do_try_state());
        assert_ok!(LiquidityBook::do_try_state());
        assert_ok!(Tusd::do_try_state());
    });
}

/// A claim of the staking pallet does not sell a staker's part of a subnet position that
/// is worth less than the pallet's dust floor, and the staker gets nothing for that part.
/// A basket's part of each of a validator's subnet positions is above that floor only
/// when its claim is large. So the least that a harvest must bring is a thousand times
/// the floor: a part of a position is then sold if the position is a thousandth of the
/// validator's fund or more. It is also above the least claim that the staking pallet
/// carries out at all.
#[test]
fn the_least_harvest_is_far_above_what_a_claim_leaves_unsold() {
    rails_ext().execute_with(|| {
        let least: u64 = <Runtime as pallet_rails::Config>::MinHarvest::get().into();
        let dust = pallet_subtensor::BasketClaimSliceDustTao::<Runtime>::get();
        assert!(dust > 0);
        assert!(least >= 1_000 * dust, "{least} against a floor of {dust}");
        let threshold: u64 = pallet_subtensor::RootClaimableThreshold::<Runtime>::get(NetUid::ROOT)
            .saturating_to_num();
        assert!(
            least > threshold,
            "{least} against a least claim of {threshold}"
        );
    });
}

/// A call that declares more weight than one extrinsic may have never enters a block. The
/// calls of a basket declare what their unstakes read of the list of the hotkeys that the
/// basket's account stakes at, and a harvest declares the claim of the staking pallet on
/// top. This holds them to the limits of a block at their worst: the longest list that
/// the account can come to have, and the largest fund that one claim may handle.
#[test]
fn the_heaviest_calls_of_a_basket_fit_in_a_block() {
    rails_ext().execute_with(|| {
        let most = <Runtime as frame_system::Config>::BlockWeights::get()
            .get(DispatchClass::Normal)
            .max_extrinsic
            .expect("an extrinsic has a largest weight");
        let validators: Vec<AccountId> = (0..8).map(|index| root_validator(0xD0 + index)).collect();
        open_basket(&validators);
        let vault = Rails::basket_account(BASKET);
        let longest: Vec<AccountId> = (0..BASKET_MAX_STAKING_HOTKEYS)
            .map(|place| AccountId::from([place as u8 + 1; 32]))
            .collect();
        pallet_subtensor::StakingHotkeys::<Runtime>::insert(&vault, longest);

        // A harvest at a validator whose fund is as large as one claim may handle. The
        // staking pallet reads its record of the vault's claims before and after.
        let heaviest_harvest = <Runtime as pallet_rails::Config>::WeightInfo::harvest_basket()
            .saturating_add(SubtensorModule::root_claim_hotkey_declared_weight())
            .saturating_add(<Runtime as frame_system::Config>::DbWeight::get().reads(2))
            .saturating_add(Rails::sweep_weight_bound());
        assert!(heaviest_harvest.all_lte(most), "{heaviest_harvest:?}");
        let harvest = pallet_rails::Call::<Runtime>::harvest_basket {
            basket: BASKET,
            validator: validators[0].clone(),
        };
        assert!(
            harvest
                .get_dispatch_info()
                .call_weight
                .all_lte(heaviest_harvest)
        );

        // A rebalance, with the most unstakes that one can do.
        let rebalance = pallet_rails::Call::<Runtime>::rebalance_basket { basket: BASKET }
            .get_dispatch_info()
            .call_weight;
        assert!(rebalance.all_lte(most), "{rebalance:?}");

        // A sale arrives in an attestation, which is weighed for the heaviest order: it
        // takes less than a quarter of a block.
        let sale = pallet_rails::Call::<Runtime>::attest {
            attestation: Attestation::Order {
                bridge: BASE,
                nonce: 0,
                body: wire::encode_order(&Order {
                    source: SpokeAsset::Basket(BASKET),
                    ..order(
                        0,
                        UNIT,
                        Destination::Stable {
                            to: wallet(),
                            coin: 0,
                        },
                    )
                })
                .try_into()
                .unwrap(),
            },
            signature: [0; 65],
        }
        .get_dispatch_info()
        .call_weight;
        assert!(sale.all_lte(most), "{sale:?}");
        let gas = <Runtime as pallet_evm::Config>::GasWeightMapping::weight_to_gas(sale);
        let block_gas = <Runtime as pallet_evm::Config>::BlockGasLimit::get().low_u64();
        assert!(gas < block_gas / 4, "{gas}");
    });
}

/// The staking pallet knows the accounts of the hub on this runtime: no other account
/// adds a hotkey to the list of the hotkeys that a vault stakes at. Each unstake of the
/// vault reads the stake at every hotkey of that list.
#[test]
fn no_other_account_adds_a_staking_hotkey_to_a_vault_of_the_hub() {
    rails_ext().execute_with(|| {
        let rejects = SubtensorModule::account_rejects_staking_hotkey_growth;
        for hub_account in [
            Rails::alpha_vault(),
            Rails::basket_account(0),
            Rails::basket_account(BASKET),
            Rails::basket_account(u16::MAX),
            Rails::hub_account(),
            Rails::reserve_account(),
            Rails::hook_account(),
            Rails::tao_vault(),
        ] {
            assert!(rejects(&hub_account));
        }
        // Other accounts decide for themselves, and so do the accounts of other pallets.
        assert!(!rejects(&account(0xB0)));
        assert!(!rejects(&LiquidityBook::account_id()));

        // Someone stakes on root and sends the stake to the account of a basket.
        let validators = [root_validator(0xD0), root_validator(0xD1)];
        open_basket(&validators);
        let vault = Rails::basket_account(BASKET);
        let sender = account(0xB1);
        fund(&sender, 100 * UNIT);
        assert_ok!(SubtensorModule::add_stake(
            RuntimeOrigin::signed(sender.clone()),
            validators[0].clone(),
            NetUid::ROOT,
            UNIT.into()
        ));
        let send = || {
            SubtensorModule::transfer_stake(
                RuntimeOrigin::signed(sender.clone()),
                vault.clone(),
                validators[0].clone(),
                NetUid::ROOT,
                NetUid::ROOT,
                (UNIT / 2).into(),
            )
        };
        assert_eq!(
            send().unwrap_err().error,
            pallet_subtensor::Error::<Runtime>::CannotUseSystemAccount.into()
        );
        assert!(pallet_subtensor::StakingHotkeys::<Runtime>::get(&vault).is_empty());

        // The basket stakes there itself after a purchase. A gift to that stake is refused
        // too: it would move what a share is worth by an amount nobody bought.
        let (status, shares, _) = deliver(&order(
            0,
            4_000 * UNIT,
            Destination::Basket {
                basket: BASKET,
                to: wallet(),
            },
        ));
        assert_eq!(status, 1);
        let listed = pallet_subtensor::StakingHotkeys::<Runtime>::get(&vault);
        assert_eq!(listed.len(), 2);
        assert_eq!(
            send().unwrap_err().error,
            pallet_subtensor::Error::<Runtime>::CannotUseSystemAccount.into()
        );
        assert_eq!(
            pallet_subtensor::StakingHotkeys::<Runtime>::get(&vault),
            listed
        );
        assert_eq!(basket_staked(), shares);
        assert_ok!(Rails::do_try_state());
    });
}

/// The benchmarks of the hub run every route of an order on this runtime, through the
/// staking pallet. They get their subnets and their service from the staking pallet's
/// benchmark fixtures. This runs the same routes on those fixtures: if a fixture falls
/// behind what staking needs, the reference benchmarks would fail, and so does this.
#[cfg(feature = "runtime-benchmarks")]
#[test]
fn the_staking_fixtures_of_the_benchmarks_carry_every_route() {
    rails_ext().execute_with(|| {
        let sold = <SubtensorModule as RailsStaking<AccountId>>::benchmark_subnet(4);
        let bought = <SubtensorModule as RailsStaking<AccountId>>::benchmark_subnet(5);
        let service = <SubtensorModule as RailsStaking<AccountId>>::benchmark_service(sold);
        assert_ne!(sold, bought);
        for (netuid, token) in [(sold, 0x65), (bought, 0x66)] {
            assert_ok!(Rails::open_market(
                RuntimeOrigin::root(),
                netuid,
                (1_000_000 * UNIT).into()
            ));
            assert_ok!(Rails::list_market(
                RuntimeOrigin::root(),
                netuid,
                BASE,
                H160::repeat_byte(token)
            ));
        }
        let settle = |nonce: u64, source: SpokeAsset, amount: u64, destination| {
            let (status, amount_out, gas) = deliver(&Order {
                source,
                ..order(nonce, amount, destination)
            });
            assert_eq!(status, 1, "order {nonce} did not settle");
            assert!(gas < GAS_LIMIT, "{gas}");
            amount_out
        };
        let to_stable = Destination::Stable {
            to: wallet(),
            coin: 0,
        };
        let credits = |netuid| Destination::Credits {
            netuid,
            service: service.clone(),
            beneficiary: wallet(),
        };
        let alpha = |netuid| Destination::Alpha {
            netuid,
            to: wallet(),
        };

        // The stablecoin for an alpha token, and for credits.
        let shares = settle(0, SpokeAsset::Stable, 4_000 * UNIT, alpha(sold));
        assert!(settle(1, SpokeAsset::Stable, 100 * UNIT, credits(sold)) > 0);
        // An alpha token for another, for the stablecoin, and for credits.
        let source = SpokeAsset::Alpha(sold);
        assert!(settle(2, source, shares / 4, alpha(bought)) > 0);
        assert!(settle(3, source, shares / 4, to_stable) > 0);
        assert!(settle(4, source, shares / 4, credits(sold)) > 0);

        // A route that fails at its last step is refunded, and leaves nothing behind.
        let supply = pallet_rails::AlphaSupply::<Runtime>::get(sold, BASE);
        let (status, ..) = deliver(&Order {
            source,
            min_out: u64::MAX,
            ..order(5, shares / 8, alpha(bought))
        });
        assert_eq!(status, 2);
        assert_eq!(
            pallet_rails::AlphaSupply::<Runtime>::get(sold, BASE),
            supply
        );

        // A validator basket at the root validators of the fixtures: bought with the
        // stablecoin, harvested, rebalanced and sold.
        let validators: Vec<AccountId> = (0..8)
            .map(<SubtensorModule as RailsStaking<AccountId>>::benchmark_root_validator)
            .collect();
        open_basket(&validators);
        let basket = Destination::Basket {
            basket: BASKET,
            to: wallet(),
        };
        let shares = settle(6, SpokeAsset::Stable, 4_000 * UNIT, basket);
        assert_eq!(basket_staked(), shares);
        assert_ok!(Rails::harvest_basket(
            RuntimeOrigin::signed(account(0xB0)),
            BASKET,
            validators[7].clone()
        ));
        let period = <Runtime as pallet_rails::Config>::BasketPeriod::get();
        System::set_block_number(System::block_number() + period);
        assert_ok!(Rails::rebalance_basket(
            RuntimeOrigin::signed(account(0xB0)),
            BASKET
        ));
        let for_stable = Destination::Stable {
            to: wallet(),
            coin: 0,
        };
        assert!(settle(7, SpokeAsset::Basket(BASKET), shares / 2, for_stable) > 0);
        assert_ok!(Rails::do_try_state());
        assert_ok!(LiquidityBook::do_try_state());
        assert_ok!(Tusd::do_try_state());
    });
}

/// A rise of the nominator minimum (admin-utils `sudo_set_nominator_min_required_stake`)
/// sweeps the nominations below it, but not a basket's stake at its validators: the hub
/// booked that stake, and a basket that holds less than it booked takes no order.
#[test]
fn a_rise_of_the_nominator_minimum_leaves_a_small_basket_whole() {
    rails_ext().execute_with(|| {
        open_basket(&[root_validator(0xD0)]);
        let to_basket = Destination::Basket {
            basket: BASKET,
            to: wallet(),
        };
        // 400 dollars: about one TAO staked at the validator.
        let (status, shares, _) = deliver(&order(0, 400 * UNIT, to_basket));
        assert_eq!(status, 1);
        let staked = basket_staked();
        assert!(staked > 0 && shares > 0, "{staked} {shares}");

        assert_ok!(
            pallet_admin_utils::Pallet::<Runtime>::sudo_set_nominator_min_required_stake(
                RuntimeOrigin::root(),
                staked * 2
            )
        );
        assert_eq!(basket_staked(), staked);

        // The basket still sells, harvests and rebalances.
        let (status, ..) = deliver(&Order {
            source: SpokeAsset::Basket(BASKET),
            ..order(1, shares / 2, Destination::NativeTao { to: account(0xB0) })
        });
        assert_eq!(status, 1);
        let period = <Runtime as pallet_rails::Config>::BasketPeriod::get();
        System::set_block_number(System::block_number() + period);
        assert_ok!(Rails::rebalance_basket(
            RuntimeOrigin::signed(account(0xB1)),
            BASKET
        ));
        assert_ok!(Rails::do_try_state());
    });
}

/// The staking pallet tells the accounts of the tUSD/TAO pool from others by the pallet
/// id in `subtensor_runtime_common`: it is the pool's, and no coldkey is swapped into
/// either account, as the swap would move tUSD and pool shares there.
#[test]
fn no_coldkey_is_swapped_into_an_account_of_the_pool() {
    rails_ext().execute_with(|| {
        let source = account(0xE0);
        let cost = SubtensorModule::get_key_swap_cost();
        assert_ok!(Balances::force_set_balance(
            RuntimeOrigin::root(),
            source.clone().into(),
            cost + TaoBalance::from(EXISTENTIAL_DEPOSIT)
        ));
        for pool in [
            LiquidityBook::account_id(),
            LiquidityBook::protocol_account(),
        ] {
            assert!(subtensor_runtime_common::rails::is_pool_account(&pool));
            assert_noop!(
                SubtensorModule::do_swap_coldkey(&source, &pool),
                pallet_subtensor::Error::<Runtime>::CannotUseSystemAccount
            );
        }
        assert!(!subtensor_runtime_common::rails::is_pool_account(&source));
    });
}

/// A coldkey swap into an account that exists needs that account's consent. tUSD and pool
/// shares are kept outside the accounts of the system pallet, and the swap merges them: an
/// account that holds nothing else exists all the same.
#[test]
fn a_coldkey_swap_into_a_holder_of_tusd_or_of_pool_shares_needs_its_consent() {
    rails_ext().execute_with(|| {
        let cost = SubtensorModule::get_key_swap_cost();
        let source = account(0xE1);
        let tusd = TusdBalance::from(5 * UNIT);
        let bin = pallet_liquidity_book::ActiveId::<Runtime>::get();
        let holder_of_tusd = account(0xE2);
        assert_ok!(Tusd::mint(BASE, &holder_of_tusd, tusd));
        let holder_of_shares = account(0xE3);
        pallet_liquidity_book::Positions::<Runtime>::insert(&holder_of_shares, bin, 1u128);

        assert_ok!(Balances::force_set_balance(
            RuntimeOrigin::root(),
            source.clone().into(),
            cost + cost + TaoBalance::from(EXISTENTIAL_DEPOSIT)
        ));
        for holder in [&holder_of_tusd, &holder_of_shares] {
            assert!(!System::account_exists(holder));
            assert_noop!(
                SubtensorModule::do_swap_coldkey(&source, holder),
                pallet_subtensor::Error::<Runtime>::ColdkeySwapDestinationNotAllowed
            );
        }

        assert_ok!(SubtensorModule::allow_coldkey_swap_from(
            RuntimeOrigin::signed(holder_of_tusd.clone()),
            Some(source.clone())
        ));
        assert_ok!(Tusd::mint(BASE, &source, tusd));
        assert_ok!(SubtensorModule::do_swap_coldkey(&source, &holder_of_tusd));
        assert_eq!(Tusd::balance(&holder_of_tusd), tusd + tusd);
    });
}

/// While root holds the chain in safe mode, the call filter refuses the rails, so the
/// pool refuses their attestations too: a block does not fill with attestations that
/// fail at dispatch and are charged their whole weight. They are valid again when safe
/// mode ends. The guardian can still pause the hub, and cannot resume it.
#[test]
fn safe_mode_refuses_attestations_in_the_pool_and_lets_the_guardian_pause() {
    use frame_support::unsigned::ValidateUnsigned;
    use node_subtensor_runtime::RuntimeCall;
    use pallet_rails::AttestationProof;
    use sp_runtime::{
        traits::Dispatchable,
        transaction_validity::{InvalidTransaction, TransactionSource},
    };

    rails_ext().execute_with(|| {
        // An order that waits for the validator's attestation.
        let pending = order(0, 100 * UNIT, Destination::NativeTusd { to: account(0x22) });
        let attestation = Attestation::Order {
            bridge: BASE,
            nonce: 0,
            body: wire::encode_order(&pending).try_into().unwrap(),
        };
        let signature = sign(&transport::attestation_digest(
            <node_subtensor_runtime::RailsHubDomain as frame_support::traits::Get<u32>>::get(),
            Rails::genesis_hash(),
            &attestation,
        ));
        let attest = pallet_rails::Call::<Runtime>::attest {
            attestation: attestation.clone(),
            signature,
        };
        // Anyone can wrap the public signature as a proof: it is refused the same way.
        let attest_with_proof = pallet_rails::Call::<Runtime>::attest_with_proof {
            attestation,
            proof: Box::new(AttestationProof::Secp256k1(signature)),
        };
        let calls = [attest.clone(), attest_with_proof];
        for call in &calls {
            assert!(Rails::validate_unsigned(TransactionSource::External, call).is_ok());
        }
        let guardian = account(0x6D);
        assert_ok!(Rails::set_guardian(
            RuntimeOrigin::root(),
            Some(guardian.clone())
        ));

        // Root enters safe mode.
        assert_ok!(pallet_safe_mode::Pallet::<Runtime>::force_enter(
            RuntimeOrigin::root()
        ));
        for call in &calls {
            assert_eq!(
                Rails::validate_unsigned(TransactionSource::External, call),
                Err(InvalidTransaction::Call.into())
            );
            assert_eq!(
                Rails::pre_dispatch(call),
                Err(InvalidTransaction::Call.into())
            );
        }
        // The guardian pauses the hub, and cannot resume it.
        let paused = |paused: bool| -> RuntimeCall {
            pallet_rails::Call::<Runtime>::set_paused { paused }.into()
        };
        assert_ok!(paused(true).dispatch(RuntimeOrigin::signed(guardian.clone())));
        assert!(pallet_rails::Paused::<Runtime>::get());
        // Resuming is filtered for a signed origin (root passes every filter).
        let refused = paused(false)
            .dispatch(RuntimeOrigin::signed(guardian.clone()))
            .expect_err("safe mode refuses resuming the hub");
        assert_eq!(
            refused.error,
            frame_system::Error::<Runtime>::CallFiltered.into()
        );
        assert!(pallet_rails::Paused::<Runtime>::get());

        // Safe mode ends: the attestation is valid again and records the order.
        assert_ok!(pallet_safe_mode::Pallet::<Runtime>::force_exit(
            RuntimeOrigin::root()
        ));
        assert_ok!(Rails::set_paused(RuntimeOrigin::root(), false));
        assert!(Rails::validate_unsigned(TransactionSource::External, &attest).is_ok());
        assert!(Rails::pre_dispatch(&attest).is_ok());
        assert_ok!(RuntimeCall::from(attest).dispatch(RuntimeOrigin::none()));
        assert!(pallet_rails::Receipts::<Runtime>::get(BASE, 0).is_some());
    });
}
