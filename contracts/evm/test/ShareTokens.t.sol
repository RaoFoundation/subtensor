// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Wire} from "../src/Wire.sol";
import {BasketToken} from "../src/tokens/BasketToken.sol";
import {RailsToken} from "../src/tokens/RailsToken.sol";
import {Fixture} from "./Fixture.sol";

/// Canonical TAO is a share of what the hub stakes on root, and every share token takes the
/// hub's totals of all chains: lazy accounting, no write per holder. A basket token is a
/// minimal proxy of one code.
contract ShareTokensTest is Fixture {
    function totals(uint8 asset, uint16 netuid, uint64 stake, uint64 shares)
        internal
        returns (uint64 nonce)
    {
        nonce = hubNonce++;
        Wire.Totals[] memory batch = new Wire.Totals[](1);
        batch[0] = Wire.Totals(asset, netuid, stake, shares);
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, Wire.encodeTotals(nonce, batch));
    }

    /// The hub's rate of `stake` and `shares`, with its virtual stake and shares.
    function hubRate(uint256 stake, uint256 shares) internal view returns (uint256) {
        return (stake + tao.VIRTUAL()) * tao.RATE_SCALE() / (shares + tao.VIRTUAL());
    }

    function test_TaoIsMintedAsSharesAtTheHubsRate() public {
        credit(Wire.ASSET_TAO, 0, alice, uint64(2 * UNIT), 1.25e18);
        assertEq(tao.balanceOf(alice), 2 * UNIT);
        assertEq(tao.rate(), 1.25e18);
        assertEq(tao.convertToAssets(tao.balanceOf(alice)), 2.5 * 1e9);
        assertEq(tao.principalOf(alice), 2.5 * 1e9);
    }

    function test_TheHubsTotalsSetWhatAShareIsWorth() public {
        credit(Wire.ASSET_TAO, 0, alice, uint64(4 * UNIT), 1e18);
        totals(Wire.ASSET_TAO, 0, uint64(110 * UNIT), uint64(100 * UNIT));
        assertEq(tao.hubStake(), 110 * UNIT);
        assertEq(tao.hubShares(), 100 * UNIT);
        assertEq(tao.rate(), hubRate(110 * UNIT, 100 * UNIT));
        // No holder's balance changed: what it is worth did.
        assertEq(tao.balanceOf(alice), 4 * UNIT);
        assertEq(tao.convertToAssets(4 * UNIT), 4 * UNIT * hubRate(110 * UNIT, 100 * UNIT) / 1e18);
        // As the hub's own rate: within a part in a hundred thousand of stake over shares.
        assertApproxEqRel(tao.rate(), 1.1e18, 1e13);
    }

    function test_LateTotalsChangeNothing() public {
        uint64 early = hubNonce++;
        totals(Wire.ASSET_TAO, 0, uint64(120 * UNIT), uint64(100 * UNIT));
        Wire.Totals[] memory batch = new Wire.Totals[](1);
        batch[0] = Wire.Totals(Wire.ASSET_TAO, 0, uint64(UNIT), uint64(UNIT));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, Wire.encodeTotals(early, batch));
        assertEq(tao.rate(), hubRate(120 * UNIT, 100 * UNIT));
    }

    function test_TotalsAreNineteenBytesAToken_AndAPartOfOneIsRefused() public {
        Wire.Totals[] memory batch = new Wire.Totals[](2);
        batch[0] = Wire.Totals(Wire.ASSET_TAO, 0, uint64(UNIT), uint64(UNIT));
        batch[1] = Wire.Totals(Wire.ASSET_ALPHA, 64, uint64(UNIT), uint64(UNIT));
        bytes memory body = Wire.encodeTotals(hubNonce++, batch);
        assertEq(body.length, 64 + 2 * 19);
        bytes memory cut = new bytes(body.length - 1);
        for (uint256 i = 0; i < cut.length; ++i) cut[i] = body[i];
        vm.expectRevert();
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, cut);
    }

    function test_OneMessageCarriesTheTotalsOfManyTokens() public {
        credit(Wire.ASSET_TAO, 0, alice, uint64(UNIT), 1e18);
        BasketToken basket = registerBasket(1, "Root Top 10", "TOP10");
        Wire.Totals[] memory batch = new Wire.Totals[](3);
        batch[0] = Wire.Totals(Wire.ASSET_TAO, 0, uint64(130 * UNIT), uint64(100 * UNIT));
        // A token that is not here is passed over.
        batch[1] = Wire.Totals(Wire.ASSET_ALPHA, 64, uint64(UNIT), uint64(UNIT));
        batch[2] = Wire.Totals(Wire.ASSET_BASKET, 1, uint64(150 * UNIT), uint64(100 * UNIT));
        uint64 nonce = hubNonce++;
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, Wire.encodeTotals(nonce, batch));
        assertTrue(portal.processed(nonce));
        assertEq(tao.rate(), hubRate(130 * UNIT, 100 * UNIT));
        assertEq(basket.rate(), hubRate(150 * UNIT, 100 * UNIT));
    }

    function test_TotalsOfATokenThatIsNotHereChangeNothing() public {
        totals(Wire.ASSET_ALPHA, 64, uint64(UNIT), uint64(UNIT));
        assertTrue(portal.processed(hubNonce - 1));
    }

    function test_OnlyThePortalReportsTotals() public {
        vm.expectRevert(RailsToken.OnlyPortal.selector);
        tao.report(1, 1, 1);
    }

    function test_ABasketTokenIsAMinimalProxyOfOneCode() public {
        BasketToken first = registerBasket(1, "Root Top 10", "TOP10");
        BasketToken second = registerBasket(2, "Other", "OTHER");
        assertEq(address(first), portal.basketTokenAddress(1));
        // EIP-1167: 45 bytes that delegate to the code.
        assertEq(address(first).code.length, 45);
        assertEq(address(second).code.length, 45);
        assertEq(
            keccak256(address(first).code),
            keccak256(
                abi.encodePacked(
                    hex"363d3d373d3d3d363d73",
                    address(portal.basketCode()),
                    hex"5af43d82803e903d91602b57fd5bf3"
                )
            )
        );
        // Each keeps its own name, symbol and balances.
        assertEq(first.symbol(), "TOP10");
        assertEq(second.symbol(), "OTHER");
        credit(Wire.ASSET_BASKET, 1, alice, uint64(3 * UNIT), 1e18);
        assertEq(first.balanceOf(alice), 3 * UNIT);
        assertEq(second.balanceOf(alice), 0);
        assertEq(address(first.portal()), address(portal));
        // A holder sells at its own token.
        vm.prank(alice);
        first.sell(uint64(UNIT), toTao(alice), 0, type(uint64).max);
        assertEq(lastOrder().source, Wire.ASSET_BASKET);
        assertEq(lastOrder().sourceNetuid, 1);
    }

    function test_TheCodeOfTheBasketsIsNoToken() public {
        BasketToken code = portal.basketCode();
        vm.expectRevert(RailsToken.OnlyPortal.selector);
        code.initialize(1, "x", "x");
    }
}
