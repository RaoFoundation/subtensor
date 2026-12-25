// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";

import {IPsm3} from "../interfaces/IPsm3.sol";
import {MockSavings} from "./MockSavings.sol";

interface IMintable {
    function mint(address to, uint256 amount) external;
}

/// @notice Spark's PSM3 for test networks: swaps USDC (6 decimals), USDS (18) and sUSDS
/// at par and at the rate of sUSDS. It mints what it pays out and keeps what it takes in,
/// so it must be allowed to mint the stablecoins. Never deploy it where it could be
/// mistaken for money.
contract MockPsm3 is IPsm3 {
    using SafeERC20 for IERC20;

    address public immutable usdc;
    address public immutable usds;
    MockSavings public immutable susds;

    error UnknownAsset(address asset);
    error Slippage();

    constructor(address usdc_, address usds_, MockSavings susds_) {
        usdc = usdc_;
        usds = usds_;
        susds = susds_;
    }

    /// @dev The value of `amount` of `asset` in USDS units (18 decimals, 1e27 for sUSDS
    /// rate), rounded down.
    function _value(address asset, uint256 amount) private view returns (uint256) {
        if (asset == usdc) return amount * 1e12;
        if (asset == usds) return amount;
        if (asset == address(susds)) return amount * susds.rate() / 1e27;
        revert UnknownAsset(asset);
    }

    /// @dev The amount of `asset` worth `value` USDS units, rounded down or up.
    function _amount(address asset, uint256 value, bool up) private view returns (uint256) {
        if (asset == usdc) return up ? (value + 1e12 - 1) / 1e12 : value / 1e12;
        if (asset == usds) return value;
        if (asset == address(susds)) {
            uint256 r = susds.rate();
            return up ? (value * 1e27 + r - 1) / r : value * 1e27 / r;
        }
        revert UnknownAsset(asset);
    }

    function previewSwapExactIn(address assetIn, address assetOut, uint256 amountIn)
        public
        view
        returns (uint256)
    {
        return _amount(assetOut, _value(assetIn, amountIn), false);
    }

    function previewSwapExactOut(address assetIn, address assetOut, uint256 amountOut)
        public
        view
        returns (uint256)
    {
        return _amount(assetIn, _value(assetOut, amountOut), true);
    }

    function swapExactIn(
        address assetIn,
        address assetOut,
        uint256 amountIn,
        uint256 minAmountOut,
        address receiver,
        uint256
    ) external returns (uint256 amountOut) {
        amountOut = previewSwapExactIn(assetIn, assetOut, amountIn);
        if (amountOut < minAmountOut) revert Slippage();
        _take(assetIn, amountIn);
        _give(assetOut, receiver, amountOut);
    }

    /// @notice Assets that the PSM has run out of, for tests: a swap that pays one fails.
    mapping(address asset => bool) public dry;

    error NoLiquidity(address asset);

    function setDry(address asset, bool dry_) external {
        dry[asset] = dry_;
    }

    function swapExactOut(
        address assetIn,
        address assetOut,
        uint256 amountOut,
        uint256 maxAmountIn,
        address receiver,
        uint256
    ) external returns (uint256 amountIn) {
        if (dry[assetOut]) revert NoLiquidity(assetOut);
        amountIn = previewSwapExactOut(assetIn, assetOut, amountOut);
        if (amountIn > maxAmountIn) revert Slippage();
        _take(assetIn, amountIn);
        _give(assetOut, receiver, amountOut);
    }

    function _take(address asset, uint256 amount) private {
        if (asset == address(susds)) susds.burn(msg.sender, amount);
        else IERC20(asset).safeTransferFrom(msg.sender, address(this), amount);
    }

    function _give(address asset, address to, uint256 amount) private {
        if (asset == address(susds)) {
            susds.mint(to, amount);
            return;
        }
        // Pays from what it holds, and mints what it lacks.
        uint256 held = IERC20(asset).balanceOf(address(this));
        if (held < amount) IMintable(asset).mint(address(this), amount - held);
        IERC20(asset).safeTransfer(to, amount);
    }
}
