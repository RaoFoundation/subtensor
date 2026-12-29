// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {
    Ownable2StepUpgradeable
} from "@openzeppelin/contracts-upgradeable/access/Ownable2StepUpgradeable.sol";
import {Initializable} from "@openzeppelin/contracts-upgradeable/proxy/utils/Initializable.sol";
import {UUPSUpgradeable} from "@openzeppelin/contracts-upgradeable/proxy/utils/UUPSUpgradeable.sol";
import {
    PausableUpgradeable
} from "@openzeppelin/contracts-upgradeable/utils/PausableUpgradeable.sol";
import {BitMaps} from "@openzeppelin/contracts/utils/structs/BitMaps.sol";

import {RailsIsm} from "./RailsIsm.sol";
import {RateLimit} from "./RateLimit.sol";
import {Vault} from "./Vault.sol";
import {Wire} from "./Wire.sol";
import {IAmlOracle} from "./interfaces/IAmlOracle.sol";
import {IMailbox} from "./interfaces/IMailbox.sol";
import {
    IMessageRecipient,
    ISpecifiesInterchainSecurityModule
} from "./interfaces/IMessageRecipient.sol";
import {IPortal} from "./interfaces/IPortal.sol";
import {AlphaToken} from "./tokens/AlphaToken.sol";
import {BasketToken} from "./tokens/BasketToken.sol";
import {CanonicalTao} from "./tokens/CanonicalTao.sol";
import {TokenDeployer} from "./tokens/TokenDeployer.sol";
import {TokenRegistry} from "./tokens/TokenRegistry.sol";

/// @title The portal of the canonical rails on one chain.
/// @notice It turns what a payer locked in the vault or burned of a canonical token into an
/// order for the hub on Bittensor, and it carries out what the hub answers: release the
/// stablecoin, mint a canonical token, create a subnet's alpha token or the token of a
/// validator basket.
///
/// The portal holds no stablecoin and no tokens, and takes no approvals. Payers deposit at
/// the vault and sell at the tokens, which are not upgradeable. What an upgrade of the
/// portal could do is mint canonical tokens and release the stablecoin within the vault's
/// rate limit: that is why the owner is a timelock, and why a guardian can pause.
///
/// The stablecoin leaves the vault at a limited rate. The portal keeps what the hub told
/// it to pay and the vault has not released yet (`owed`), and anyone can have it paid as
/// the allowance refills (`claim`).
///
/// The payer pays for nothing but what the order pays with. An order goes to the hub as
/// an event (`OrderEncoded`): the hub's bridge validators read it here and attest it on
/// Bittensor. The hub's answers come through the Hyperlane Mailbox, signed by the same
/// validators (`RailsIsm`), and a relayer that the operator pays delivers them. A payer
/// needs none of this chain's coin beyond the gas of its own transaction. A payer can be
/// any account: a wallet with a key, or a contract.
///
/// The portal starts stopped: it takes no order until the hub's start message arrives.
///
/// The portal serves no address that an AML oracle lists (`amlOracles`): a deposit or a
/// sale by one reverts, and what the hub tells it to pay to one is frozen here (`frozen`).
/// Only the owner releases it, to an account it names, and no sooner than `RELEASE_DELAY`
/// after it scheduled the release (`scheduleRelease`, `release`); until then the guardian
/// or the owner can cancel it. If an oracle cannot answer, the portal stops: a deposit reverts, and a
/// message of the hub waits with the relayer until the oracle answers again.
///
/// A deposit of the stablecoin must fit the limits of this chain, in dollars: the least
/// and the most of one deposit, an hourly rate for the chain, for each subnet and for
/// each validator basket, and a cap on what this portal holds in escrow. The limits are the hub's: the hub's admin sets
/// them, the hub enforces them on every message, and it sends each portal a copy
/// (`hubLimits`). The portal applies its copy before the vault takes the funds, so that a
/// deposit that the hub would refund is not taken at all. It applies no limit above its
/// own hard ceiling (`ceiling`), which only the owner moves: a forged message of the hub
/// cannot raise what this portal lets in. The copy counts the stablecoin only. The hub
/// also counts the canonical tokens in dollars, and what the other portals of the chain
/// carry: the hub's count is the one that holds.
///
/// The portal takes an order only if it holds an order slot. A slot is the hub's promise
/// to answer one order: the hub has set aside what it needs to send that answer. The hub
/// says how far the portal's orders may go (`orderLimit`), and the orders below that
/// limit that the portal has not sent are its slots. The limit arrives with the hub's
/// messages. It is a total that the hub never lowers, so the portal keeps the highest it
/// has seen: a message that is late or lost costs no slot, and none counts twice. So this
/// chain never takes a payer's funds for an order that the hub could not answer: if the
/// hub's answers do not arrive, or the hub is not paid for them, the slots run out and
/// the next payer keeps the funds.
///
/// Wrapped gamma (lock-and-mint) is not in this version. Its message kind and the place
/// of its tokens (`wrappedGamma`) are reserved, and the portal refuses the message.
///
/// Upgradeable (UUPS). The owner upgrades, configures and resumes. The guardian only
/// pauses.
contract Portal is
    Initializable,
    UUPSUpgradeable,
    Ownable2StepUpgradeable,
    PausableUpgradeable,
    IPortal,
    IMessageRecipient,
    ISpecifiesInterchainSecurityModule
{
    using BitMaps for BitMaps.BitMap;
    using RateLimit for RateLimit.Window;

    /// @notice The hard ceiling of this portal: the most that it lets each limit of the
    /// hub be, in dollars with 9 decimals. See `Wire.Limits`.
    struct Ceiling {
        uint64 escrowCap;
        uint64 perMessage;
        uint64 chainHourly;
        uint64 netuidHourly;
        uint64 basketHourly;
    }

    /// @notice What a deployment puts before the name and before the symbol of every
    /// token that its portal creates. Both are empty at the canonical deployment. Any
    /// other deployment names itself here, as a test does ("TEST unofficial " and
    /// "TEST-"), so that no wallet shows its tokens under the canonical names.
    struct Label {
        string name;
        string symbol;
    }

    /// @notice The hourly rate of a subnet, where the hub gave it one of its own.
    /// @param version The version of the hub's limits that set it.
    struct NetuidLimit {
        uint64 version;
        bool own;
        uint64 hourly;
    }

    /// @notice The seconds over which a used rate refills: one hour.
    uint64 public constant LIMIT_PERIOD = 1 hours;
    /// @notice The least amount of one order, with 9 decimals: a thousandth of a token or
    /// of a dollar.
    uint64 public constant MIN_ORDER = 1_000_000;

    /// @notice The transport.
    IMailbox public mailbox;
    /// @notice The transport domain of Bittensor.
    uint32 public hubDomain;
    /// @notice The hub's account on Bittensor: the only sender this portal obeys.
    bytes32 public hub;
    /// @notice The security module the transport verifies the hub's messages with. Zero
    /// selects the transport's default.
    address public interchainSecurityModule;
    /// @notice May pause, and nothing else.
    address public guardian;

    /// @notice The vault that holds the stablecoin.
    Vault public vault;
    /// @notice Canonical TAO.
    CanonicalTao public tao;
    /// @notice The alpha token of each subnet that has one.
    mapping(uint16 netuid => AlphaToken) public alphaTokens;
    /// @notice The netuid of each alpha token, plus one. Zero for any other address.
    mapping(address token => uint256) private _netuidPlusOne;

    /// @notice The sequence number of the next order.
    uint64 public nextOrder;
    /// @notice The hub's messages that were carried out, by nonce.
    BitMaps.BitMap private _processed;

    /// @notice The dollars that the hub told this portal to pay to an address and that
    /// the vault has not released yet, with 9 decimals. The vault releases at a
    /// limited rate. What does not fit when the hub's answer arrives is on record here
    /// and is paid by `claim` as the allowance refills.
    mapping(address recipient => uint256) public owed;
    /// @notice The sum of `owed`.
    uint256 public totalOwed;

    /// @notice The order limit: this portal takes the orders whose nonce is below it. The
    /// highest limit that a message of the hub has brought. The hub raises its limit as
    /// far as it has set aside a place in its queue and the transport's charge for the
    /// answers, and never lowers it.
    uint64 public orderLimit;

    /// @notice The hub's limits for this chain, as the newest message of the hub said
    /// them. Until the first message they are the limits that every chain starts with on
    /// the hub. The portal applies them under its ceiling: see `limits`.
    Wire.Limits public hubLimits;
    /// @notice The version of the hub's limits that `hubLimits` holds.
    uint64 public limitsVersion;
    /// @notice The hard ceiling. Only the owner sets it.
    Ceiling public ceiling;
    /// @notice The hourly rate of each subnet that the hub gave a rate of its own.
    mapping(uint16 netuid => NetuidLimit) public netuidLimits;

    /// @notice The dollars in escrow here, with 9 decimals: what the vault locked for
    /// orders, less what the hub told this portal to pay out. The hub never
    /// has a portal pay out more than was locked at it.
    uint256 public escrowed;
    /// @dev What deposits have used of the chain's hourly rate, in dollars.
    RateLimit.Window private _deposits;
    /// @dev What deposits for a subnet's token have used of its hourly rate, in dollars.
    mapping(uint16 netuid => RateLimit.Window) private _subnetDeposits;
    /// @dev For each deposit, by the order's nonce: when it was made, above bit 32, and for
    /// one for a subnet's token, the netuid plus one, below. If the hub refunds the order,
    /// the deposit gives back what the rates still count of it.
    mapping(uint64 order => uint256) private _depositSubnetPlusOne;

    /// @notice Reserved for lock-and-mint: the wrapped gamma token of each subnet.
    /// Nothing sets it in this version.
    mapping(uint16 netuid => address) public wrappedGamma;

    /// @notice The token of each validator basket that has one, by the basket's id.
    mapping(uint16 basket => BasketToken) public basketTokens;
    /// @dev The id of each basket token's basket, plus one. Zero for any other address.
    mapping(address token => uint256) private _basketPlusOne;
    /// @dev What deposits that name a basket have used of its hourly rate, in dollars.
    mapping(uint16 basket => RateLimit.Window) private _basketDeposits;
    /// @dev For a deposit that names a basket: the basket's id plus one, by the order's
    /// nonce. As `_depositSubnetPlusOne`.
    mapping(uint64 order => uint256) private _depositBasketPlusOne;

    /// @notice This deployment's label: see `Label`. Set once, when the portal is
    /// initialized, and nothing changes it.
    Label public label;

    /// @notice Whether the hub started this portal. Until then it takes no order.
    bool public started;
    /// @notice The AML oracles: the portal serves no address that one of them lists.
    IAmlOracle[] public amlOracles;
    /// @notice What the hub told this portal to pay to a listed address: kept here until
    /// the owner releases it (`release`), by recipient and asset, in the asset's 9 decimals. The netuid or basket of a
    /// token is in the upper bits of the key: `asset << 16 | netuid`.
    mapping(address recipient => mapping(uint256 asset => uint256)) public frozen;
    /// @notice The dollars frozen here, all recipients together. The vault keeps them: they
    /// count among the portal's liabilities, so no sweep of surplus takes them.
    uint256 public totalFrozen;
    /// @dev The hub's number of the message that gave each alpha token its current name.
    mapping(uint16 netuid => uint64) private _nameNonce;
    /// @notice The part of `owed` that is to be paid in each stablecoin, numbered as an
    /// order numbers it (see `Wire.Destination`). A number that names no coin of the vault
    /// counts as 0, the recipient's choice.
    mapping(address recipient => mapping(uint16 coin => uint256)) public owedIn;
    /// @notice The code that every basket token runs. Each basket token is a minimal proxy
    /// of it (EIP-1167) with balances, a name and a symbol of its own.
    BasketToken public basketCode;
    /// @notice The earliest time of each scheduled release of frozen funds, by its id
    /// (`releaseId`). Zero for none.
    mapping(bytes32 id => uint256) public releaseAt;

    /// @notice How long a scheduled release of frozen funds waits, on top of the owner's
    /// own timelock: time for the guardian to see it and cancel it.
    uint256 public constant RELEASE_DELAY = 7 days;

    /// @notice The order `nonce` for the hub, as the hub decodes it.
    event OrderEncoded(uint64 indexed nonce, bytes body);
    event OrderSent(
        uint64 indexed nonce,
        address indexed payer,
        uint8 source,
        uint16 sourceNetuid,
        uint64 amount,
        Wire.Destination destination,
        uint64 minOut,
        uint64 deadline
    );
    /// @notice A credit of the hub was carried out: a token was minted, or the stablecoin
    /// was paid or put on record as owed (see `StablePaid`). `answersOrder`, `order` and
    /// `refund` name the order it answers, if it answers one.
    event Credited(
        uint64 indexed nonce,
        address indexed to,
        uint8 asset,
        uint16 netuid,
        uint64 amount,
        bool answersOrder,
        uint64 indexed order,
        bool refund
    );
    event TokenCreated(uint16 indexed netuid, address token, string name, string symbol);
    event TokenRenamed(uint16 indexed netuid, string name);
    event BasketTokenCreated(uint16 indexed basket, address token, string name, string symbol);
    /// @notice The hub's registry lists another address for a token than the one it has.
    event RegistryMismatch(uint16 indexed netuid, address listed, address token);
    event HubSet(bytes32 hub);
    event Started(uint64 indexed nonce);
    event BasketComposition(uint64 indexed nonce, bytes body);
    event ValidatorsChanged(uint64 indexed nonce, uint32 epoch, uint32 threshold);
    event AmlOraclesSet(IAmlOracle[] oracles);
    /// @notice The hub told this portal to pay a listed address: the payment is frozen.
    event Frozen(
        uint64 indexed nonce, address indexed to, uint8 asset, uint16 netuid, uint64 amount
    );
    /// @notice The owner scheduled a release of `amount` frozen for `from` under `key` to
    /// `to`, which `release` carries out from `at`.
    event ReleaseScheduled(
        bytes32 indexed id,
        address indexed from,
        uint256 key,
        address to,
        uint256 amount,
        uint256 at
    );
    event ReleaseCancelled(bytes32 indexed id);
    event Released(bytes32 indexed id);
    event InterchainSecurityModuleSet(address module);
    event GuardianSet(address guardian);
    /// @notice The vault paid `amount` of the stablecoin to `to`. `stillOwed` is what the
    /// vault's allowance did not cover yet.
    event StablePaid(address indexed to, uint256 amount, uint256 stillOwed);
    /// @notice The vault could not pay `to` now: it is still owed `amount` in `coin`, which
    /// `claim` pays.
    event PaymentDeferred(address indexed to, uint16 coin, uint256 amount);
    /// @notice The hub's message `nonce` brought version `version` of the chain's limits.
    event LimitsSet(uint64 indexed nonce, uint64 version, Wire.Limits limits);
    /// @notice The hub's message `nonce` brought the hourly rate of `netuid`: one of its
    /// own, or with `own` false the rate that the chain's limits give every subnet.
    event NetuidLimitSet(
        uint64 indexed nonce, uint64 version, uint16 indexed netuid, bool own, uint64 hourly
    );
    event CeilingSet(Ceiling ceiling);
    /// @notice The hub's message `nonce` raised the order limit to `orderLimit`.
    event OrderLimitRaised(uint64 indexed nonce, uint64 orderLimit);

    error OnlyMailbox();
    error Expired();
    error OnlyVault();
    error OnlyGuardianOrOwner();
    error NotACanonicalToken(address caller);
    error NotTheHub(uint32 origin, bytes32 sender);
    error AlreadyProcessed(uint64 nonce);
    error UnknownMessage(uint8 kind);
    error UnknownAsset(uint8 asset);
    error NoSuchToken(uint16 netuid);
    error TokenExists(uint16 netuid);
    error NoSuchBasket(uint16 basket);
    error BasketExists(uint16 basket);
    error AmountTooSmall();
    error SameAsset();
    error NoSuchRoute();
    /// @notice The hub has not started this portal yet.
    error NotStarted();
    /// @notice An AML oracle lists the address.
    error Sanctioned(address account);
    /// @notice The deposit is less than the least of one deposit. In dollars with 9
    /// decimals.
    error DepositTooSmall(uint256 amount, uint256 least);
    /// @notice The deposit is more than one message carries.
    error DepositTooLarge(uint256 amount, uint256 most);
    /// @notice With the deposit this portal would hold more in escrow than the cap.
    error EscrowCapExceeded(uint256 escrow, uint256 cap);
    /// @notice The hub told this portal to pay out more of the stablecoin than is in
    /// escrow here. The hub never does: the message is not the hub's, or the hub is wrong.
    error NotInEscrow(uint256 amount, uint256 escrowed);
    /// @notice Lock-and-mint is not in this version: the message is reserved.
    error LockAndMintDisabled();
    /// @notice The portal holds no order slot: its next order is not below the order
    /// limit, so the hub has not promised an answer to it. The hub's messages are on their
    /// way, or its account for them is not paid into. Nothing was taken from the payer.
    error NoOrderSlot();
    /// @notice The release is not scheduled, or its time `at` has not come.
    error ReleaseNotReady(uint256 at);

    /// @custom:oz-upgrades-unsafe-allow constructor
    constructor() {
        _disableInitializers();
    }

    /// @param owner_ The timelock.
    /// @param interchainSecurityModule_ The security module for the hub's messages. Set
    /// it here, so that the portal never trusts another one, not for a moment.
    /// @param vault_ The vault, deployed for this proxy's address.
    /// @param ceiling_ The hard ceiling. See `ceiling`.
    function initialize(
        address owner_,
        address guardian_,
        IMailbox mailbox_,
        address interchainSecurityModule_,
        uint32 hubDomain_,
        bytes32 hub_,
        Vault vault_,
        Ceiling calldata ceiling_,
        Label calldata label_,
        IAmlOracle[] memory amlOracles_
    ) external initializer {
        __Ownable_init(owner_);
        __Ownable2Step_init();
        __Pausable_init();
        __UUPSUpgradeable_init();
        mailbox = mailbox_;
        interchainSecurityModule = interchainSecurityModule_;
        hubDomain = hubDomain_;
        hub = hub_;
        _setAmlOracles(amlOracles_);
        guardian = guardian_;
        vault = vault_;
        // The limits that every chain starts with on the hub (`ChainLimits::PHASE_ONE`):
        // 50,000 dollars in escrow, 2,000 a message, 5,000 an hour for the chain, 2,000
        // an hour for a subnet and for a basket, and deposits of five dollars or more.
        hubLimits = Wire.Limits({
            escrowCap: 50_000e9,
            perMessage: 2_000e9,
            chainHourly: 5_000e9,
            netuidHourly: 2_000e9,
            minDeposit: 5e9,
            basketHourly: 2_000e9
        });
        ceiling = ceiling_;
        emit CeilingSet(ceiling_);
        label = label_;
        tao = TokenDeployer.createTao(label_.name, label_.symbol);
        basketCode = TokenDeployer.createBasketCode();
        emit HubSet(hub_);
        emit GuardianSet(guardian_);
        emit InterchainSecurityModuleSet(interchainSecurityModule_);
    }

    // ---------------------------------------------------------------- orders to the hub

    /// @inheritdoc IPortal
    function deposited(
        address payer,
        uint16 coin,
        uint64 dollars,
        Wire.Destination calldata destination,
        uint64 minOut,
        uint64 deadline
    ) external whenNotPaused returns (uint64 nonce) {
        if (msg.sender != address(vault)) revert OnlyVault();
        if (!started) revert NotStarted();
        _admit(dollars, destination);
        // The coin the payer paid in travels with the order: a refund returns in it.
        return _send(payer, Wire.ASSET_STABLE, coin, dollars, destination, minOut, deadline);
    }

    /// @inheritdoc IPortal
    function liabilities() external view returns (uint256) {
        return escrowed + totalOwed + totalFrozen;
    }

    /// @inheritdoc IPortal
    function sold(
        address payer,
        uint64 amount,
        Wire.Destination calldata destination,
        uint64 minOut,
        uint64 deadline
    ) external whenNotPaused returns (uint64 nonce) {
        if (msg.sender == address(tao)) {
            return _send(payer, Wire.ASSET_TAO, 0, amount, destination, minOut, deadline);
        }
        uint256 netuidPlusOne = _netuidPlusOne[msg.sender];
        if (netuidPlusOne != 0) {
            // forge-lint: disable-next-line(unsafe-typecast)
            uint16 netuid = uint16(netuidPlusOne - 1);
            return _send(payer, Wire.ASSET_ALPHA, netuid, amount, destination, minOut, deadline);
        }
        uint256 basketPlusOne = _basketPlusOne[msg.sender];
        if (basketPlusOne == 0) revert NotACanonicalToken(msg.sender);
        // forge-lint: disable-next-line(unsafe-typecast)
        uint16 basket = uint16(basketPlusOne - 1);
        return _send(payer, Wire.ASSET_BASKET, basket, amount, destination, minOut, deadline);
    }

    /// @dev Counts a deposit of `amount` dollars against the limits, or reverts: the
    /// whole call does, and the vault takes nothing. The deposit's order is the next one
    /// that this portal sends.
    function _admit(uint64 amount, Wire.Destination calldata destination) private {
        Wire.Limits memory current = limits();
        if (amount < current.minDeposit) revert DepositTooSmall(amount, current.minDeposit);
        if (amount > current.perMessage) revert DepositTooLarge(amount, current.perMessage);
        uint256 escrow = escrowed + amount;
        if (escrow > current.escrowCap) revert EscrowCapExceeded(escrow, current.escrowCap);
        escrowed = escrow;
        _deposits.consumeUnder(current.chainHourly, LIMIT_PERIOD, amount);
        // Credits name the subnet at a netuid now, a rate of the hub names a market: the
        // hub alone counts credits under the subnet's market.
        if (destination.kind == Wire.TO_ALPHA) {
            _subnetDeposits[destination.netuid].consumeUnder(
                netuidHourly(destination.netuid), LIMIT_PERIOD, amount
            );
            _depositSubnetPlusOne[nextOrder] =
                block.timestamp << 32 | uint256(destination.netuid) + 1;
            return;
        }
        _depositSubnetPlusOne[nextOrder] = block.timestamp << 32;
        if (destination.kind == Wire.TO_BASKET) {
            _basketDeposits[destination.netuid].consumeUnder(
                current.basketHourly, LIMIT_PERIOD, amount
            );
            _depositBasketPlusOne[nextOrder] = uint256(destination.netuid) + 1;
        }
    }

    /// @notice The limits that this portal applies to a deposit now, in dollars with 9
    /// decimals: the hub's, and no cap above the ceiling's.
    function limits() public view returns (Wire.Limits memory current) {
        current = hubLimits;
        Ceiling memory top = ceiling;
        if (current.escrowCap > top.escrowCap) current.escrowCap = top.escrowCap;
        if (current.perMessage > top.perMessage) current.perMessage = top.perMessage;
        if (current.chainHourly > top.chainHourly) current.chainHourly = top.chainHourly;
        if (current.netuidHourly > top.netuidHourly) current.netuidHourly = top.netuidHourly;
        if (current.basketHourly > top.basketHourly) current.basketHourly = top.basketHourly;
    }

    /// @notice The hourly rate that this portal applies now to deposits for the token of
    /// `netuid`, a market's id: the subnet's own if the hub gave it one, else the one that
    /// the chain's limits give every subnet, and never above the ceiling's. Credits are
    /// not counted under it: the hub counts them under the subnet's market.
    function netuidHourly(uint16 netuid) public view returns (uint64 hourly) {
        NetuidLimit memory limit = netuidLimits[netuid];
        hourly = limit.own ? limit.hourly : hubLimits.netuidHourly;
        uint64 top = ceiling.netuidHourly;
        if (hourly > top) hourly = top;
    }

    /// @notice The least and the most dollars, with 9 decimals, that a deposit for
    /// `destination` can lock now. `most` is zero while the portal takes no order: it is
    /// paused or not started, or it holds no order slot. A deposit between the two can still be
    /// refunded by the hub, which counts more than this portal sees.
    function depositBounds(Wire.Destination calldata destination)
        external
        view
        returns (uint256 least, uint256 most)
    {
        Wire.Limits memory current = limits();
        least = current.minDeposit;
        if (paused() || !started || orderSlots() == 0) return (least, 0);
        most = current.perMessage;
        uint256 room = _deposits.availableUnder(current.chainHourly, LIMIT_PERIOD, block.timestamp);
        if (room < most) most = room;
        if (destination.kind == Wire.TO_ALPHA) {
            room = _subnetDeposits[destination.netuid].availableUnder(
                netuidHourly(destination.netuid), LIMIT_PERIOD, block.timestamp
            );
            if (room < most) most = room;
        } else if (destination.kind == Wire.TO_BASKET) {
            room = _basketDeposits[destination.netuid].availableUnder(
                current.basketHourly, LIMIT_PERIOD, block.timestamp
            );
            if (room < most) most = room;
        }
        room = current.escrowCap > escrowed ? current.escrowCap - escrowed : 0;
        if (room < most) most = room;
    }

    /// @notice How many more orders this portal can take now: the orders below the order
    /// limit that it has not sent. Each order uses one slot.
    function orderSlots() public view returns (uint64) {
        return orderLimit - nextOrder;
    }

    /// @notice Whether an AML oracle lists `account`. Reverts if an oracle cannot answer:
    /// the portal does not guess.
    function isSanctioned(address account) public view returns (bool) {
        for (uint256 i = 0; i < amlOracles.length; i++) {
            if (amlOracles[i].isSanctioned(account)) return true;
        }
        return false;
    }

    function _send(
        address payer,
        uint8 source,
        uint16 sourceNetuid,
        uint64 amount,
        Wire.Destination calldata destination,
        uint64 minOut,
        uint64 deadline
    ) private returns (uint64 nonce) {
        if (!started) revert NotStarted();
        // An order takes a slot until the hub answers it, and the relayer pays the gas of
        // the answer. A sale of dust, or an order that is past its deadline before it is
        // sent, would only take a slot and gas from everyone else. A deposit has the
        // chain's least deposit instead.
        if (amount == 0 || (source != Wire.ASSET_STABLE && amount < MIN_ORDER)) {
            revert AmountTooSmall();
        }
        if (deadline <= block.timestamp) revert Expired();
        if (isSanctioned(payer)) revert Sanctioned(payer);
        // A stablecoin's number that names no coin of the vault pays in the recipient's
        // own choice (`Vault.payoutIn`). The order of the vault's interest, whose payer
        // is the portal, is the vault's own (`Vault.reportInterest`).
        if (payer != address(this)) {
            Wire.check(destination);
            // Nor does it serve a listed address that the order pays here, or that its
            // credits are for.
            address served = destination.kind == Wire.TO_CREDITS
                ? destination.beneficiary
                : Wire.isAddress(destination.kind)
                    ? address(uint160(uint256(destination.recipient)))
                    : address(0);
            if (served != address(0) && isSanctioned(served)) revert Sanctioned(served);
        }
        // The hub would refund an order that asks for what it pays with.
        if (_isAsset(destination, source, sourceNetuid)) revert SameAsset();
        if (_tradesABasketForAToken(destination.kind, source)) revert NoSuchRoute();
        // The order uses a slot: it is below the order limit, so the hub has set aside
        // what its answer needs. Without one the whole call reverts, and the vault or the
        // token takes nothing.
        nonce = nextOrder;
        if (nonce >= orderLimit) revert NoOrderSlot();
        nextOrder = nonce + 1;
        bytes memory body = Wire.encode(
            Wire.Order({
                version: Wire.ORDER_VERSION,
                nonce: nonce,
                payer: payer,
                source: source,
                sourceNetuid: sourceNetuid,
                amount: amount,
                destination: destination.kind,
                destinationNetuid: destination.netuid,
                recipient: destination.recipient,
                beneficiary: destination.beneficiary,
                minOut: minOut,
                deadline: deadline
            })
        );
        // The hub's validators read the order from this event.
        emit OrderEncoded(nonce, body);
        emit OrderSent(nonce, payer, source, sourceNetuid, amount, destination, minOut, deadline);
    }

    /// @dev Whether `destination` is the asset `source`, of the subnet or the basket
    /// `sourceNetuid` if it is the token of one.
    function _isAsset(Wire.Destination calldata destination, uint8 source, uint16 sourceNetuid)
        private
        pure
        returns (bool)
    {
        if (source == Wire.ASSET_STABLE) return destination.kind == Wire.TO_STABLE;
        if (source == Wire.ASSET_TAO) return destination.kind == Wire.TO_TAO;
        uint8 same = source == Wire.ASSET_ALPHA ? Wire.TO_ALPHA : Wire.TO_BASKET;
        return destination.kind == same && destination.netuid == sourceNetuid;
    }

    /// @dev Whether an order that pays with `source` for a destination of `kind` is one
    /// that the hub does not take: a basket token for an alpha token, for credits or for
    /// another basket token, or an alpha token for a basket token. A basket is bought
    /// with the stablecoin or with TAO, and sold for the stablecoin, TAO or tUSD.
    function _tradesABasketForAToken(uint8 kind, uint8 source) private pure returns (bool) {
        if (source == Wire.ASSET_BASKET) {
            return kind == Wire.TO_ALPHA || kind == Wire.TO_CREDITS || kind == Wire.TO_BASKET;
        }
        return source == Wire.ASSET_ALPHA && kind == Wire.TO_BASKET;
    }

    // ---------------------------------------------------------------- answers of the hub

    /// @inheritdoc IMessageRecipient
    /// @dev Reverts while paused: the transport keeps the message and delivers it again.
    function handle(uint32 origin, bytes32 sender, bytes calldata body)
        external
        payable
        whenNotPaused
    {
        if (msg.sender != address(mailbox)) revert OnlyMailbox();
        if (origin != hubDomain || sender != hub) revert NotTheHub(origin, sender);
        uint8 kind = Wire.kind(body);
        if (kind == Wire.KIND_CREDIT) {
            Wire.Credit memory credit = Wire.decodeCredit(body);
            // Before the payment, which calls other contracts. If the payment fails, the
            // whole message does, and the limit with it.
            _raiseOrderLimit(credit.nonce, credit.orderLimit);
            _credit(credit);
        } else if (kind == Wire.KIND_REGISTER_TOKEN) {
            TokenRegistry.registerAlpha(body, _processed, alphaTokens, _netuidPlusOne, label.name);
        } else if (kind == Wire.KIND_ORDER_LIMIT) {
            (uint64 nonce, uint64 limit) = Wire.decodeOrderLimit(body);
            _markProcessed(nonce);
            _raiseOrderLimit(nonce, limit);
        } else if (kind == Wire.KIND_LIMITS) {
            _setLimits(Wire.decodeLimits(body));
        } else if (kind == Wire.KIND_NETUID_LIMIT) {
            _setNetuidLimit(Wire.decodeNetuidLimit(body));
        } else if (kind == Wire.KIND_REGISTER_BASKET) {
            TokenRegistry.registerBasket(
                body, _processed, basketTokens, _basketPlusOne, basketCode, label.name, label.symbol
            );
        } else if (kind == Wire.KIND_VALIDATOR_SET) {
            (uint64 nonce, uint32 epoch, uint32 threshold, address[] memory validators) =
                Wire.decodeValidatorSet(body);
            _markProcessed(nonce);
            // The set before the change signed this message; the new one signs the
            // messages after it.
            RailsIsm(interchainSecurityModule)
                .setValidators(nonce + 1, epoch, threshold, validators);
            emit ValidatorsChanged(nonce, epoch, threshold);
        } else if (kind == Wire.KIND_RENAME_TOKEN) {
            TokenRegistry.rename(body, _processed, alphaTokens, _nameNonce, label.name);
        } else if (kind == Wire.KIND_BASKET) {
            // For explorers only: they read the validators and weights from the body
            // (`Wire.decodeBasket`: three words, then 36 bytes a validator). The first two
            // words are the kind and the nonce.
            uint64 nonce = Wire.decodeStart(body);
            _markProcessed(nonce);
            emit BasketComposition(nonce, body);
        } else if (kind == Wire.KIND_TOTALS) {
            // Two words, then 19 bytes a token (`Wire.decodeTotals`). A slice past the end
            // reverts, so a body that is not whole entries is refused.
            uint64 nonce = Wire.decodeStart(body);
            _markProcessed(nonce);
            for (uint256 at = 64; at < body.length; at += Wire.TOTALS_SIZE) {
                bytes calldata entry = body[at:at + Wire.TOTALS_SIZE];
                _report(
                    nonce,
                    uint8(entry[0]),
                    uint16(bytes2(entry[1:3])),
                    uint64(bytes8(entry[3:11])),
                    uint64(bytes8(entry[11:19]))
                );
            }
        } else if (kind == Wire.KIND_START) {
            uint64 nonce = Wire.decodeStart(body);
            _markProcessed(nonce);
            started = true;
            emit Started(nonce);
        } else if (kind == Wire.KIND_MINT_GAMMA) {
            revert LockAndMintDisabled();
        } else {
            revert UnknownMessage(kind);
        }
    }

    /// @dev The hub's messages arrive in any order, and the version of the hub's limits
    /// only rises. So the portal keeps the limits of the highest version: a message that
    /// arrives late, or that says a version again, changes nothing.
    function _setLimits(Wire.LimitsUpdate memory update) private {
        _markProcessed(update.nonce);
        if (update.version <= limitsVersion) return;
        limitsVersion = update.version;
        hubLimits = update.limits;
        emit LimitsSet(update.nonce, update.version, update.limits);
    }

    /// @dev As `_setLimits`, for the rate of one subnet: each subnet keeps the rate of
    /// the highest version that named it.
    function _setNetuidLimit(Wire.NetuidLimitUpdate memory update) private {
        _markProcessed(update.nonce);
        if (update.version <= netuidLimits[update.netuid].version) return;
        netuidLimits[update.netuid] =
            NetuidLimit({version: update.version, own: update.own, hourly: update.hourly});
        emit NetuidLimitSet(update.nonce, update.version, update.netuid, update.own, update.hourly);
    }

    /// @dev The hub's limit is a total that never falls, and the hub's messages arrive in
    /// any order. So the portal keeps the highest limit: a message that arrives late, or
    /// that says a limit again, changes nothing, and no slot counts twice.
    function _raiseOrderLimit(uint64 nonce, uint64 limit) private {
        if (limit <= orderLimit) return;
        orderLimit = limit;
        emit OrderLimitRaised(nonce, limit);
    }

    /// @notice Whether the hub's message `nonce` was carried out.
    function processed(uint64 nonce) external view returns (bool) {
        return _processed.get(nonce);
    }

    /// @dev The transport delivers a message once. This also holds if the transport or its
    /// security module is replaced.
    function _markProcessed(uint64 nonce) private {
        if (_processed.get(nonce)) revert AlreadyProcessed(nonce);
        _processed.set(nonce);
    }

    function _credit(Wire.Credit memory credit) private {
        _markProcessed(credit.nonce);
        if (credit.asset == Wire.ASSET_STABLE) credit.netuid = _coin(credit.netuid);
        emit Credited(
            credit.nonce,
            credit.to,
            credit.asset,
            credit.netuid,
            credit.amount,
            credit.answersOrder,
            credit.order,
            credit.refund
        );
        // A listed address gets nothing: what the hub told this portal to pay it is frozen
        // here for good. The stablecoin leaves escrow, as it would on a payment.
        bool listed = isSanctioned(credit.to);
        if (listed) {
            frozen[credit.to][uint256(credit.asset) << 16 | credit.netuid] += credit.amount;
            emit Frozen(credit.nonce, credit.to, credit.asset, credit.netuid, credit.amount);
        }
        if (credit.asset == Wire.ASSET_STABLE) {
            uint256 amount = credit.amount;
            if (amount > escrowed) revert NotInEscrow(amount, escrowed);
            // `Credited`, above, is the event of this change.
            // forge-lint: disable-next-line(missing-events-arithmetic)
            escrowed -= amount;
            // A deposit that the hub refunds counted for nothing on the hub: it gives
            // back what it used of the hourly rates here. The portal's own interest too,
            // which anyone can report: a refunded report must not use up the rate.
            if (credit.answersOrder && credit.refund) _giveBack(credit.order, credit.amount);
            if (listed) {
                totalFrozen += amount;
                return;
            }
            // The portal's own interest came back: it stays in the vault as surplus.
            if (credit.to == address(this)) return;
            // A payment that the stablecoin refuses (a recipient on its blocklist, a coin
            // the vault cannot swap to now) must not hold the hub's message: the queue of
            // the hub would fill with answers that never leave it. The debt stays on
            // record, and `claim` pays it when the stablecoin takes it.
            _owe(credit.to, credit.netuid, amount);
        } else if (!listed) {
            _mint(credit.asset, credit.netuid, credit.to, credit.amount, credit.rate, credit.nonce);
        }
    }

    /// @dev The number that a payment in `coin` is kept under: 0, the recipient's choice,
    /// for a number that names no coin of the vault, which pays it so (`Vault.payoutIn`).
    function _coin(uint16 coin) private view returns (uint16) {
        return coin > vault.tokenCount() ? 0 : coin;
    }

    /// @dev Puts `amount` on record as owed to `to` in `coin`, and pays what can be paid now.
    function _owe(address to, uint16 coin, uint256 amount) private {
        owed[to] += amount;
        owedIn[to][coin] += amount;
        totalOwed += amount;
        _pay(to, coin);
    }

    /// @dev Mints `amount` of the canonical token of `asset` and `netuid` to `to`.
    function _mint(
        uint8 asset,
        uint16 netuid,
        address to,
        uint256 amount,
        uint256 rate,
        uint64 nonce
    ) private {
        if (asset == Wire.ASSET_TAO) {
            tao.mint(to, amount, rate, nonce);
        } else if (asset == Wire.ASSET_ALPHA) {
            AlphaToken token = alphaTokens[netuid];
            // Reverts until the token's registration arrives; the transport tries again.
            if (address(token) == address(0)) revert NoSuchToken(netuid);
            token.mint(to, amount, rate, nonce);
        } else if (asset == Wire.ASSET_BASKET) {
            BasketToken token = basketTokens[netuid];
            // As an alpha token: the credit waits for the token's registration.
            if (address(token) == address(0)) revert NoSuchBasket(netuid);
            token.mint(to, amount, rate, nonce);
        } else {
            revert UnknownAsset(asset);
        }
    }

    /// @notice The id of the release of `amount`, frozen for `from` under `key` (as in
    /// `frozen`), to `to`.
    function releaseId(address from, uint256 key, address to, uint256 amount)
        public
        pure
        returns (bytes32)
    {
        return keccak256(abi.encode(from, key, to, amount));
    }

    /// @notice Schedules the release of `amount` frozen for `from` under `key` to `to`.
    /// Only the owner, which is the timelock; `release` carries it out after
    /// `RELEASE_DELAY`.
    function scheduleRelease(address from, uint256 key, address to, uint256 amount)
        external
        onlyOwner
    {
        bytes32 id = releaseId(from, key, to, amount);
        uint256 at = block.timestamp + RELEASE_DELAY;
        releaseAt[id] = at;
        emit ReleaseScheduled(id, from, key, to, amount, at);
    }

    /// @notice Cancels a scheduled release. The guardian or the owner.
    function cancelRelease(bytes32 id) external {
        if (msg.sender != guardian && msg.sender != owner()) revert OnlyGuardianOrOwner();
        delete releaseAt[id];
        emit ReleaseCancelled(id);
    }

    /// @notice Releases what `scheduleRelease` scheduled, once its time has come: the
    /// stablecoin is owed to `to` and paid as the vault's allowance goes, a token is minted
    /// to it at the rate on record. Only the owner; `to` must not be listed.
    function release(address from, uint256 key, address to, uint256 amount)
        external
        onlyOwner
        whenNotPaused
    {
        bytes32 id = releaseId(from, key, to, amount);
        uint256 at = releaseAt[id];
        if (at == 0 || block.timestamp < at) revert ReleaseNotReady(at);
        if (to == address(0) || isSanctioned(to)) revert Sanctioned(to);
        delete releaseAt[id];
        // Reverts on more than is frozen there.
        frozen[from][key] -= amount;
        uint8 asset = uint8(key >> 16);
        uint16 netuid = uint16(key);
        emit Released(id);
        if (asset == Wire.ASSET_STABLE) {
            // The dollars stay among the liabilities: frozen before, owed now.
            totalFrozen -= amount;
            _owe(to, _coin(netuid), amount);
        } else {
            _mint(asset, netuid, to, amount, 0, 0);
        }
    }

    /// @dev Hands the hub's totals to the token that they are of. A token that does not
    /// exist here has no holders to show them to: they change nothing.
    function _report(uint64 nonce, uint8 asset, uint16 netuid, uint64 stake, uint64 shares)
        private
    {
        address token;
        if (asset == Wire.ASSET_TAO) token = address(tao);
        else if (asset == Wire.ASSET_ALPHA) token = address(alphaTokens[netuid]);
        else if (asset == Wire.ASSET_BASKET) token = address(basketTokens[netuid]);
        else revert UnknownAsset(asset);
        if (token == address(0)) return;
        AlphaToken(token).report(stake, shares, nonce);
    }

    /// @dev Gives back the `amount` dollars that the deposit of `order` used of the
    /// chain's hourly rate, and of the rate of the subnet whose token it bought.
    function _giveBack(uint64 order, uint64 amount) private {
        uint256 packed = _depositSubnetPlusOne[order];
        delete _depositSubnetPlusOne[order];
        uint256 since = packed >> 32;
        Wire.Limits memory current = limits();
        _deposits.restoreUnder(current.chainHourly, LIMIT_PERIOD, amount, since);
        uint256 subnetPlusOne = uint32(packed);
        if (subnetPlusOne != 0) {
            // forge-lint: disable-next-line(unsafe-typecast)
            uint16 netuid = uint16(subnetPlusOne - 1);
            _subnetDeposits[netuid].restoreUnder(netuidHourly(netuid), LIMIT_PERIOD, amount, since);
        }
        uint256 basketPlusOne = _depositBasketPlusOne[order];
        if (basketPlusOne != 0) {
            delete _depositBasketPlusOne[order];
            // forge-lint: disable-next-line(unsafe-typecast)
            _basketDeposits[uint16(
                    basketPlusOne - 1
                )].restoreUnder(current.basketHourly, LIMIT_PERIOD, amount, since);
        }
    }

    /// @notice Pays `to` what it is owed in `coin`, as far as the vault's allowance goes
    /// now. Anyone may call this: the payment can only go to `to`.
    /// @return paid What was paid now.
    function claim(address to, uint16 coin) external whenNotPaused returns (uint256 paid) {
        return _pay(to, coin);
    }

    /// @dev Pays what the vault can release now of what `to` is owed, and leaves the rest
    /// on record. A payment larger than the vault's allowance, and a payment while the
    /// vault is stopped, do not fail: they wait here, in part or in whole.
    ///
    /// The debt is lowered before the vault is called. If the vault or the stablecoin
    /// refuses the transfer (a recipient on the stablecoin's blocklist, a coin that the
    /// vault cannot swap to now), the debt is restored and nothing is paid: an answer of
    /// the hub must not fail with it, or the hub's queue would fill with answers that never
    /// leave it. `claim` pays the debt when the stablecoin takes it.
    function _pay(address to, uint16 coin) private returns (uint256 paid) {
        uint256 amount = owedIn[to][coin];
        // A recipient listed after the hub's answer arrived is paid nothing: what it is
        // owed is frozen, as a payment to a listed address is, and only the owner
        // releases it (`release`).
        if (isSanctioned(to)) {
            if (amount != 0) {
                owedIn[to][coin] = 0;
                owed[to] -= amount;
                totalOwed -= amount;
                frozen[to][coin] += amount;
                totalFrozen += amount;
                // A debt is one payment's at most: within 64 bits.
                // forge-lint: disable-next-line(unsafe-typecast)
                emit Frozen(0, to, Wire.ASSET_STABLE, coin, uint64(amount));
            }
            return 0;
        }
        uint256 available = vault.releasable();
        // A part of a payment is in whole millionths of a dollar, the least that USDC
        // carries, so that no part of the debt is lost to rounding before the last.
        paid = amount <= available ? amount : available - available % 1000;
        if (paid == 0) return 0;
        owedIn[to][coin] = amount - paid;
        owed[to] -= paid;
        totalOwed -= paid;
        try vault.release(to, paid, coin) {
            emit StablePaid(to, paid, owed[to]);
        } catch {
            owedIn[to][coin] = amount;
            owed[to] += paid;
            totalOwed += paid;
            emit PaymentDeferred(to, coin, paid);
            paid = 0;
        }
    }

    /// @notice The address of the alpha token of `netuid`, whether it exists yet or not.
    function alphaTokenAddress(uint16 netuid) external view returns (address) {
        return TokenDeployer.alphaTokenAddress(netuid);
    }

    /// @notice The address of the token of the validator basket `basket`, whether it
    /// exists yet or not.
    function basketTokenAddress(uint16 basket) external view returns (address) {
        return TokenDeployer.basketTokenAddress(basketCode, basket);
    }

    // ---------------------------------------------------------------- owner and guardian

    function setHub(bytes32 hub_) external onlyOwner {
        hub = hub_;
        emit HubSet(hub_);
    }

    /// @notice Sets the AML oracles. Only the owner.
    function setAmlOracles(IAmlOracle[] calldata oracles) external onlyOwner {
        _setAmlOracles(oracles);
    }

    function _setAmlOracles(IAmlOracle[] memory oracles) private {
        amlOracles = oracles;
        emit AmlOraclesSet(oracles);
    }

    /// @notice The number of AML oracles.
    function amlOracleCount() external view returns (uint256) {
        return amlOracles.length;
    }

    function setInterchainSecurityModule(address module) external onlyOwner {
        interchainSecurityModule = module;
        emit InterchainSecurityModuleSet(module);
    }

    function setGuardian(address guardian_) external onlyOwner {
        guardian = guardian_;
        emit GuardianSet(guardian_);
    }

    /// @notice Sets the hard ceiling: the most that this portal lets each limit of the
    /// hub be. Only the owner, which is the timelock: a message of the hub cannot move it.
    function setCeiling(Ceiling calldata ceiling_) external onlyOwner {
        ceiling = ceiling_;
        emit CeilingSet(ceiling_);
    }

    /// @notice Stops orders and the hub's messages. The guardian or the owner.
    function pause() external {
        if (msg.sender != guardian && msg.sender != owner()) revert OnlyGuardianOrOwner();
        _pause();
    }

    /// @notice Resumes. Only the owner.
    function unpause() external onlyOwner {
        _unpause();
    }

    function _authorizeUpgrade(address) internal override onlyOwner {}
}
