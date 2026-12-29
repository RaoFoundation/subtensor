// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {IERC20Metadata} from "@openzeppelin/contracts/token/ERC20/extensions/IERC20Metadata.sol";
import {IERC20Permit} from "@openzeppelin/contracts/token/ERC20/extensions/IERC20Permit.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";
import {SafeCast} from "@openzeppelin/contracts/utils/math/SafeCast.sol";

import {RateLimit} from "./RateLimit.sol";
import {Wire} from "./Wire.sol";
import {IPortal} from "./interfaces/IPortal.sol";
import {IPsm3} from "./interfaces/IPsm3.sol";

/// @title The vault that holds the dollars behind tUSD, as sUSDS.
/// @notice Not upgradeable. It is where a payer deposits, so an approval of a stablecoin
/// is only ever given to code that cannot change, and that only moves the approver's funds
/// when the approver calls. The portal, which can be upgraded, can do one thing here:
/// release dollars, within a rate limit that only the owner can change.
///
/// A payer deposits any of the stablecoins that the vault takes (USDC, USDS). The vault
/// turns what arrived into sUSDS at once, through the PSM, and the portal counts the
/// deposit in dollars with 9 decimals: a stablecoin with more decimals leaves what is
/// below a billionth of a dollar to the vault. A payment leaves in the stablecoin that the
/// order named; an order that named none pays in the one that its recipient chose
/// (`setPayoutToken`), else in the vault's default one. The vault turns sUSDS back into it
/// through the PSM. If the PSM cannot pay that coin, because its liquidity of the coin ran
/// out, the payment leaves in USDS, which the PSM always pays. If the coin refuses the
/// recipient (its issuer blocked it), the payment leaves in the coin that the recipient
/// chose, if it chose another; until it does, the payment waits.
///
/// sUSDS earns. What the vault holds beyond what the portal owes is surplus, and the
/// owner takes it (`sweepSurplus`). The portal's debt never depends on the rate.
contract Vault is ReentrancyGuard {
    using SafeERC20 for IERC20;
    using RateLimit for RateLimit.Window;

    /// @notice sUSDS: what the vault holds.
    IERC20 public immutable savings;
    /// @notice The PSM that swaps the stablecoins and sUSDS.
    IPsm3 public immutable psm;
    /// @notice USDS: the dollar that sUSDS is counted in.
    IERC20 public immutable usds;
    /// @notice The portal: the only caller of `release`.
    IPortal public immutable portal;

    /// @dev The outcomes of `_tryPayOut`.
    uint8 private constant PAID = 0;
    uint8 private constant DRY = 1;
    uint8 private constant REFUSED = 2;

    /// @notice What `reportInterest` leaves of the surplus: one dollar, with 9 decimals.
    uint256 public constant INTEREST_MARGIN = 1e9;
    /// @notice Sets the release limit and the guardian, and resumes releases. A timelock.
    address public immutable owner;
    /// @notice May stop releases, and nothing else.
    address public guardian;
    /// @notice Whether releases are stopped. Deposits follow the portal's pause.
    bool public paused;
    /// @notice The allowance for releases, in dollars with 9 decimals.
    RateLimit.Window public releases;
    /// @dev The stablecoins that the vault takes and pays, with their decimals plus one.
    mapping(address token => uint8) private _decimalsPlusOne;
    /// @notice The stablecoins that the vault takes, in the order of the constructor.
    address[] public tokens;
    /// @notice What a payment goes out in, unless its recipient chose otherwise.
    address public defaultPayout;
    /// @notice The stablecoin that each recipient chose for its payments.
    mapping(address recipient => address token) public payoutToken;
    /// @notice The least time between two reports of interest, in seconds. Anyone may
    /// report, and a report that the hub refunds is surplus again: the cooldown bounds what
    /// a hub that keeps refusing costs the relayer that delivers its answers. The owner
    /// sets it.
    uint64 public interestCooldown = 1 hours;
    /// @notice When interest was last reported.
    uint64 public lastInterestReport;

    event Deposited(address indexed payer, address token, uint256 amount, uint64 indexed nonce);
    event Released(address indexed to, address token, uint256 amount);
    /// @notice The PSM could not pay `wanted`: the payment left in USDS instead.
    event PaidInUsds(address indexed to, address wanted, uint256 dollars);
    event ReleaseLimitSet(uint128 limit, uint64 period);
    event GuardianSet(address guardian);
    event PausedSet(bool paused);
    event PayoutTokenSet(address indexed recipient, address token);
    event SurplusSwept(address indexed to, address token, uint256 dollars);
    event InterestReported(uint256 dollars, uint64 indexed nonce);
    event InterestCooldownSet(uint64 cooldown);

    error OnlyOwner();
    error OnlyPortal();
    error OnlyGuardianOrOwner();
    error Paused();
    error NothingReceived();
    error ZeroAddress();
    error NotAccepted(address token);
    error TooSmall();
    error NoSurplus();
    /// @notice `token` refuses to pay `to`, and `to` chose no other coin.
    error Refused(address token, address to);
    /// @notice Interest was reported less than `interestCooldown` ago: the next report can
    /// go at `at`.
    error TooSoon(uint256 at);

    modifier onlyOwner() {
        if (msg.sender != owner) revert OnlyOwner();
        _;
    }

    /// @param tokens_ The stablecoins that the vault takes. The first is the default
    /// payout.
    /// @param releaseLimit The most that can be released at once, in dollars with 9
    /// decimals.
    /// @param releasePeriod The seconds over which a used limit refills.
    constructor(
        IERC20 savings_,
        IPsm3 psm_,
        IERC20 usds_,
        address[] memory tokens_,
        IPortal portal_,
        address owner_,
        address guardian_,
        uint128 releaseLimit,
        uint64 releasePeriod
    ) {
        if (
            address(savings_) == address(0) || address(psm_) == address(0)
                || address(portal_) == address(0) || owner_ == address(0) || tokens_.length == 0
        ) revert ZeroAddress();
        savings = savings_;
        psm = psm_;
        usds = usds_;
        portal = portal_;
        owner = owner_;
        guardian = guardian_;
        for (uint256 i = 0; i < tokens_.length; i++) {
            _decimalsPlusOne[tokens_[i]] = IERC20Metadata(tokens_[i]).decimals() + 1;
            tokens.push(tokens_[i]);
        }
        defaultPayout = tokens_[0];
        releases.retarget(releaseLimit, releasePeriod);
        emit GuardianSet(guardian_);
        emit ReleaseLimitSet(releaseLimit, releasePeriod);
    }

    /// @notice How many stablecoins the vault takes. An order numbers them from 1 in the
    /// order of `tokens`; 0 stands for the recipient's own choice.
    function tokenCount() external view returns (uint256) {
        return tokens.length;
    }

    /// @notice The place of `token` in `tokens` plus one, as an order numbers it.
    function coinOf(address token) public view returns (uint16) {
        for (uint256 i = 0; i < tokens.length; i++) {
            // forge-lint: disable-next-line(unsafe-typecast)
            if (tokens[i] == token) return uint16(i + 1);
        }
        revert NotAccepted(token);
    }

    /// @notice The stablecoin that a payment to `to` in `coin` goes out in: the coin of
    /// that number, or for 0, or a number that names no coin, the recipient's choice.
    function payoutIn(address to, uint16 coin) public view returns (address) {
        if (coin == 0 || coin > tokens.length) return payoutOf(to);
        return tokens[coin - 1];
    }

    /// @notice Whether the vault takes and pays `token`.
    function accepts(address token) public view returns (bool) {
        return _decimalsPlusOne[token] != 0;
    }

    /// @notice `amount` of `token` in dollars with 9 decimals, rounded down.
    function toDollars(address token, uint256 amount) public view returns (uint256) {
        if (!accepts(token)) revert NotAccepted(token);
        uint8 decimals = _decimalsPlusOne[token] - 1;
        return decimals >= 9 ? amount / 10 ** (decimals - 9) : amount * 10 ** (9 - decimals);
    }

    /// @notice `dollars`, with 9 decimals, in units of `token`, rounded down.
    function fromDollars(address token, uint256 dollars) public view returns (uint256) {
        if (!accepts(token)) revert NotAccepted(token);
        uint8 decimals = _decimalsPlusOne[token] - 1;
        return decimals >= 9 ? dollars * 10 ** (decimals - 9) : dollars / 10 ** (9 - decimals);
    }

    /// @notice Locks `amount` of the caller's `token` and orders `destination` for it
    /// from the hub. If the hub cannot settle the order, it has the dollars released back
    /// to the caller.
    ///
    /// The portal refuses a deposit that does not fit the limits of this chain, one that
    /// it holds no order slot for, one before the bridge started, and one of a payer that
    /// the bridge must not serve. Then the whole call reverts and nothing is taken.
    /// @param destination What the caller wants for it: the product (`kind`), the subnet
    /// (`netuid`), who receives it (`recipient`: for credits, the service's hotkey), and
    /// for credits the address on this chain that the credit is for (`beneficiary`).
    /// @param minOut The least of the destination asset the caller accepts, with 9 decimals.
    /// @param deadline Unix seconds after which the hub refunds the order.
    /// @return nonce The order's sequence number at the portal.
    function deposit(
        address token,
        uint256 amount,
        Wire.Destination calldata destination,
        uint64 minOut,
        uint64 deadline
    ) external nonReentrant returns (uint64 nonce) {
        return _deposit(token, amount, destination, minOut, deadline);
    }

    /// @notice As `deposit`, with the caller's signed permit for `amount` in place of an
    /// approval (EIP-2612).
    function depositWithPermit(
        address token,
        uint256 amount,
        Wire.Destination calldata destination,
        uint64 minOut,
        uint64 deadline,
        uint256 permitDeadline,
        uint8 v,
        bytes32 r,
        bytes32 s
    ) external nonReentrant returns (uint64 nonce) {
        // Anyone can submit a signed permit first. Then this call of `permit` fails, and
        // the approval that the permit gave stands: the transfer below decides.
        try IERC20Permit(token)
            .permit(msg.sender, address(this), amount, permitDeadline, v, r, s) {}
            catch {}
        return _deposit(token, amount, destination, minOut, deadline);
    }

    function _deposit(
        address token,
        uint256 amount,
        Wire.Destination calldata destination,
        uint64 minOut,
        uint64 deadline
    ) private returns (uint64 nonce) {
        if (!accepts(token)) revert NotAccepted(token);
        // Count what arrived, not what was asked for: some stablecoins can take a fee.
        IERC20 stable = IERC20(token);
        uint256 held = stable.balanceOf(address(this));
        stable.safeTransferFrom(msg.sender, address(this), amount);
        uint256 received = stable.balanceOf(address(this)) - held;
        if (received == 0) revert NothingReceived();
        uint256 dollars = toDollars(token, received);
        if (dollars == 0) revert TooSmall();
        stable.forceApprove(address(psm), received);
        psm.swapExactIn(token, address(savings), received, 0, address(this), 0);
        nonce = portal.deposited(
            msg.sender, coinOf(token), SafeCast.toUint64(dollars), destination, minOut, deadline
        );
        emit Deposited(msg.sender, token, received, nonce);
    }

    /// @notice Pays `dollars`, with 9 decimals, to `to` in `coin` (see `payoutIn`). Only
    /// the portal, on a credit from the hub, and within the release limit.
    function release(address to, uint256 dollars, uint16 coin) external nonReentrant {
        if (msg.sender != address(portal)) revert OnlyPortal();
        if (paused) revert Paused();
        releases.consume(dollars);
        address token = payoutIn(to, coin);
        uint8 outcome = _tryPayOut(token, dollars, to);
        if (outcome == REFUSED) {
            // The coin refuses `to`: the coin that `to` chose pays instead, if it chose
            // another. Else the whole call reverts, and the debt waits for its choice.
            address chosen = payoutToken[to];
            if (chosen == address(0) || chosen == token) revert Refused(token, to);
            token = chosen;
            outcome = _tryPayOut(token, dollars, to);
            if (outcome == REFUSED) revert Refused(token, to);
        }
        if (outcome == DRY) {
            emit PaidInUsds(to, token, dollars);
            token = address(usds);
        }
        // USDS has 18 decimals, whether or not the vault takes it from payers.
        uint256 amount = token == address(usds) ? dollars * 1e9 : fromDollars(token, dollars);
        if (outcome == DRY) _payOut(token, amount, to);
        emit Released(to, token, amount);
    }

    /// @dev Pays `dollars` to `to` in `token`: `PAID`; or reports a PSM that cannot pay
    /// `token` (`DRY`), or a coin that refuses to pay `to` (`REFUSED`), and pays nothing.
    /// USDS, which the PSM always pays, goes to `to` directly. Another coin goes from the
    /// PSM to the vault and then to `to`; what the coin refused goes back into sUSDS.
    function _tryPayOut(address token, uint256 dollars, address to) private returns (uint8) {
        if (token == address(usds)) {
            _payOut(token, dollars * 1e9, to);
            return PAID;
        }
        uint256 amount = fromDollars(token, dollars);
        if (amount == 0) return PAID;
        uint256 shares = savings.balanceOf(address(this));
        savings.forceApprove(address(psm), shares);
        try psm.swapExactOut(address(savings), token, amount, shares, address(this), 0) returns (
            uint256
        ) {
            if (IERC20(token).trySafeTransfer(to, amount)) return PAID;
            IERC20(token).forceApprove(address(psm), amount);
            psm.swapExactIn(token, address(savings), amount, 0, address(this), 0);
            return REFUSED;
        } catch {
            savings.forceApprove(address(psm), 0);
            return DRY;
        }
    }

    function _payOut(address token, uint256 amount, address to) private {
        if (amount == 0) return;
        uint256 shares = savings.balanceOf(address(this));
        savings.forceApprove(address(psm), shares);
        psm.swapExactOut(address(savings), token, amount, shares, to, 0);
    }

    /// @notice The stablecoin that a payment to `to` goes out in.
    function payoutOf(address to) public view returns (address token) {
        token = payoutToken[to];
        if (token == address(0)) token = defaultPayout;
    }

    /// @notice Chooses the stablecoin that the caller's payments go out in.
    function setPayoutToken(address token) external {
        if (!accepts(token)) revert NotAccepted(token);
        payoutToken[msg.sender] = token;
        emit PayoutTokenSet(msg.sender, token);
    }

    /// @notice What can be released now, in dollars with 9 decimals: nothing while
    /// releases are stopped.
    function releasable() external view returns (uint256) {
        return paused ? 0 : releases.availableAt(block.timestamp);
    }

    /// @notice What the vault holds, in dollars with 9 decimals, at the rate of sUSDS now.
    function holdings() public view returns (uint256) {
        uint256 shares = savings.balanceOf(address(this));
        if (shares == 0) return 0;
        return psm.previewSwapExactIn(address(savings), address(usds), shares) / 1e9;
    }

    /// @notice What the vault holds beyond what the portal owes, in dollars with 9
    /// decimals: what sUSDS earned, and what deposits left below a billionth of a dollar.
    function surplus() public view returns (uint256) {
        uint256 held = holdings();
        uint256 owes = portal.liabilities();
        return held > owes ? held - owes : 0;
    }

    /// @notice Sends what the savings earned to the hub: the surplus above what the
    /// portal owes, less `INTEREST_MARGIN` against the rounding of the PSM, and at most one
    /// message's worth. It goes as an order of the portal itself, with the destination
    /// `TO_INTEREST`: the hub mints it as tUSD into the protocol's liquidity in its pool.
    /// The portal then owes it to the hub, so that no second call sends it again. If the
    /// hub refunds it, it is surplus again. Anyone may call this, once the surplus is at
    /// least the chain's least deposit, and no sooner than `interestCooldown` after the last
    /// report.
    function reportInterest() external nonReentrant returns (uint64 nonce) {
        uint256 extra = surplus();
        if (extra <= INTEREST_MARGIN) revert NoSurplus();
        uint256 dollars = extra - INTEREST_MARGIN;
        Wire.Limits memory limits = portal.limits();
        // At least the least of one deposit: interest accrues every block, and a report of
        // dust would take an order slot and the relayer's gas for next to nothing.
        if (dollars < limits.minDeposit) revert NoSurplus();
        if (dollars > limits.perMessage) dollars = limits.perMessage;
        uint256 at = uint256(lastInterestReport) + interestCooldown;
        if (block.timestamp < at) revert TooSoon(at);
        lastInterestReport = SafeCast.toUint64(block.timestamp);
        nonce = portal.deposited(
            address(portal),
            0,
            SafeCast.toUint64(dollars),
            Wire.Destination(Wire.TO_INTEREST, 0, bytes32(0), address(0)),
            0,
            type(uint64).max
        );
        emit InterestReported(dollars, nonce);
    }

    /// @notice Pays the surplus, less a margin of `keep` dollars (9 decimals) against the
    /// rounding of the PSM, to `to` in `token`. Only the owner.
    function sweepSurplus(address to, address token, uint256 keep) external onlyOwner {
        if (!accepts(token)) revert NotAccepted(token);
        uint256 extra = surplus();
        if (extra <= keep) revert NoSurplus();
        uint256 dollars = extra - keep;
        _payOut(token, fromDollars(token, dollars), to);
        emit SurplusSwept(to, token, dollars);
    }

    function setReleaseLimit(uint128 limit, uint64 period) external onlyOwner {
        releases.retarget(limit, period);
        emit ReleaseLimitSet(limit, period);
    }

    function setGuardian(address guardian_) external onlyOwner {
        guardian = guardian_;
        emit GuardianSet(guardian_);
    }

    /// @notice Sets `interestCooldown`. Only the owner.
    function setInterestCooldown(uint64 cooldown) external onlyOwner {
        interestCooldown = cooldown;
        emit InterestCooldownSet(cooldown);
    }

    /// @notice Stops releases. The guardian or the owner.
    function pause() external {
        if (msg.sender != guardian && msg.sender != owner) revert OnlyGuardianOrOwner();
        paused = true;
        emit PausedSet(true);
    }

    /// @notice Resumes releases. Only the owner.
    function unpause() external onlyOwner {
        paused = false;
        emit PausedSet(false);
    }
}
