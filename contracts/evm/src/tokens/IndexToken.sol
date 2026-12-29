// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";

import {RailsToken} from "./RailsToken.sol";

/// @title A canonical token whose worth grows: a share of stake that earns.
/// @notice One token is one share of a vault of the hub. The number of tokens never
/// changes by itself: a token is worth more of what the vault stakes as the stake earns,
/// as wstETH is worth more stETH. The alpha token of a subnet and the token of a validator
/// basket are such tokens, and share this code.
///
/// The live rate is on Bittensor. `rate` here is what the hub reported with the newest of
/// its messages that arrived: a mint, or the totals of all chains (`report`). It is lazy
/// accounting: no holder's balance changes when the stake earns, and what a holder's
/// tokens are worth is `convertToAssets(balanceOf(holder))`. Use it for display, not to
/// price a trade: every trade settles on the hub at the hub's current values.
abstract contract IndexToken is RailsToken {
    /// @notice The scale of `rate`: `RATE_SCALE` is one unit of stake for one token.
    uint256 public constant RATE_SCALE = 1e18;
    /// @notice The virtual stake and shares of every vault on the hub
    /// (`pallet_rails::router::VIRTUAL`): the rate here is the hub's rate.
    uint256 public constant VIRTUAL = 1e6;

    /// @notice The stake that one token was worth at the hub's newest mint that arrived,
    /// times 1e18.
    uint256 public rate;
    /// @notice When `rate` arrived, in Unix seconds.
    uint256 public rateUpdatedAt;
    /// @notice The hub's number of the message that reported `rate`. The hub numbers its
    /// messages in the order it makes them.
    uint64 public rateNonce;
    /// @notice The stake behind all shares of this token, on every chain together, as the
    /// hub's newest totals said, with 9 decimals. Zero until the first totals arrive.
    uint256 public hubStake;
    /// @notice All shares of this token, on every chain together, as the hub's newest
    /// totals said. This chain's `totalSupply` is a part of it.
    uint256 public hubShares;
    /// @notice The stake that a holder's tokens were worth when the holder got them: the
    /// base for "what are my tokens worth now, against what I paid". It moves with tokens
    /// that are transferred and leaves with tokens that are sold, in proportion.
    mapping(address holder => uint256 stake) public principalOf;

    string private _name;
    string private _symbol;

    event RateReported(uint256 rate);
    event TotalsReported(uint256 stake, uint256 shares);
    event Renamed(string name);

    error AlreadyInitialized();

    constructor() ERC20("", "") {}

    /// @dev Sets the name once. The creation code takes no arguments, so the token's
    /// address depends on the portal and on what the token is of, and on nothing else.
    function _initialize(string memory name_, string memory symbol_) internal {
        if (rate != 0) revert AlreadyInitialized();
        _name = name_;
        _symbol = symbol_;
        rate = RATE_SCALE;
        rateUpdatedAt = block.timestamp;
    }

    /// @notice Gives the token a new name. Only the portal, when the hub reports that the
    /// subnet published one. The symbol stays: wallets and explorers keep it.
    function rename(string calldata name_) external onlyPortal {
        _name = name_;
        emit Renamed(name_);
    }

    function name() public view virtual override returns (string memory) {
        return _name;
    }

    function symbol() public view virtual override returns (string memory) {
        return _symbol;
    }

    /// @notice Mints `amount` to `to`. Only the portal, on a credit from the hub.
    /// @param reportedRate The rate the hub reports with the credit, or 0 if it reports
    /// none (a refund).
    /// @param nonce The hub's number of the credit. The hub's messages can arrive in
    /// another order than it made them, and one can arrive much later: the token keeps
    /// the rate of the newest.
    function mint(address to, uint256 amount, uint256 reportedRate, uint64 nonce)
        external
        onlyPortal
    {
        if (reportedRate != 0 && nonce >= rateNonce) {
            rate = reportedRate;
            rateNonce = nonce;
            rateUpdatedAt = block.timestamp;
            emit RateReported(reportedRate);
        }
        // New tokens are worth what the hub reported with them, whenever they arrive. A
        // refund reports nothing: it is worth the rate on record.
        principalOf[to] += amount * (reportedRate == 0 ? rate : reportedRate) / RATE_SCALE;
        _mint(to, amount);
    }

    /// @notice Takes the hub's totals of all chains: the stake behind all shares and their
    /// number. Only the portal, on the hub's message. As with a mint, the newest message
    /// wins: a late one changes nothing.
    function report(uint256 stake, uint256 shares, uint64 nonce) external onlyPortal {
        if (nonce < rateNonce) return;
        rateNonce = nonce;
        hubStake = stake;
        hubShares = shares;
        emit TotalsReported(stake, shares);
        if (shares == 0) return;
        rate = (stake + VIRTUAL) * RATE_SCALE / (shares + VIRTUAL);
        rateUpdatedAt = block.timestamp;
        emit RateReported(rate);
    }

    /// @notice The stake that `tokens` are worth at the last reported rate, rounded down.
    function convertToAssets(uint256 tokens) public view returns (uint256) {
        return tokens * rate / RATE_SCALE;
    }

    /// @notice The tokens that `stake` is worth at the last reported rate, rounded down.
    function convertToShares(uint256 stake) public view returns (uint256) {
        return stake * RATE_SCALE / rate;
    }

    /// @dev Keeps `principalOf` with the tokens. `mint` adds the worth of new tokens. A
    /// transfer or a burn takes the sender's principal in the proportion of the tokens
    /// that leave, rounded down, so the principals never sum to more than was added.
    function _update(address from, address to, uint256 value) internal virtual override {
        if (from == address(0)) {
            super._update(from, to, value);
            return;
        }
        uint256 held = balanceOf(from);
        super._update(from, to, value);
        uint256 moved = held == 0 ? 0 : principalOf[from] * value / held;
        principalOf[from] -= moved;
        if (to != address(0)) principalOf[to] += moved;
    }
}
