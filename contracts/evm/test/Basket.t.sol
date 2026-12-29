// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Portal} from "../src/Portal.sol";
import {Wire} from "../src/Wire.sol";
import {AlphaToken} from "../src/tokens/AlphaToken.sol";
import {BasketToken} from "../src/tokens/BasketToken.sol";
import {RailsToken} from "../src/tokens/RailsToken.sol";
import {Fixture} from "./Fixture.sol";

/// @notice The token of a validator basket on a spoke: the hub creates it, mints it when a
/// purchase settles, and a holder sells it for TAO, for tUSD or for the stablecoin.
contract BasketTest is Fixture {
    event BasketTokenCreated(uint16 indexed basket, address token, string name, string symbol);
    event RegistryMismatch(uint16 indexed netuid, address listed, address token);

    uint16 internal constant BETA = 7;
    BasketToken internal beta;

    function setUp() public override {
        super.setUp();
        beta = registerBasket(BETA, "Bittensor Validator Basket", "BETA");
    }

    /// The hub mints `amount` shares of the basket to `to`, at `rate` TAO a share.
    function mintShares(address to, uint64 amount, uint128 rate) internal {
        credit(Wire.ASSET_BASKET, BETA, to, amount, rate);
    }

    function test_TheHubCreatesTheBasketTokenWhereThePortalPutsIt() public {
        assertEq(address(beta), portal.basketTokenAddress(BETA));
        assertEq(address(beta.portal()), address(portal));
        assertEq(beta.basket(), BETA);
        assertEq(beta.name(), "Bittensor Validator Basket");
        assertEq(beta.symbol(), "BETA");
        assertEq(beta.decimals(), 9);
        assertEq(beta.rate(), 1e18);

        // Each basket has its own token, and it is not the alpha token of the subnet of
        // the same number.
        address expected = portal.basketTokenAddress(8);
        vm.expectEmit(address(portal));
        emit BasketTokenCreated(8, expected, "Second", "BETA2");
        BasketToken second = registerBasket(8, "Second", "BETA2");
        assertEq(address(second), expected);
        AlphaToken alpha = registerToken(BETA, "Seven", "SEVEN");
        assertTrue(address(alpha) != address(beta));
        assertEq(address(portal.alphaTokens(BETA)), address(alpha));
        assertEq(address(portal.basketTokens(BETA)), address(beta));
    }

    function test_ABasketTokenIsCreatedOnceAndAWrongListingIsReported() public {
        vm.expectRevert(abi.encodeWithSelector(Portal.BasketExists.selector, BETA));
        mailbox.deliver(
            portal,
            HUB_DOMAIN,
            GATEWAY,
            abi.encode(Wire.KIND_REGISTER_BASKET, hubNonce, BETA, address(0), "Again", "AGAIN")
        );

        address expected = portal.basketTokenAddress(9);
        vm.expectEmit(address(portal));
        emit RegistryMismatch(9, address(0xBAD), expected);
        mailbox.deliver(
            portal,
            HUB_DOMAIN,
            GATEWAY,
            abi.encode(Wire.KIND_REGISTER_BASKET, hubNonce++, uint16(9), address(0xBAD), "N", "N")
        );
        assertEq(address(portal.basketTokens(9)), expected);
    }

    function test_ADepositForABasketIsTheOrderTheHubReads() public {
        stable.mint(alice, 250 * USDC);
        vm.startPrank(alice);
        stable.approve(address(vault), 250 * USDC);
        vault.deposit(
            address(stable), 250 * USDC, toBasket(BETA, bob), uint64(UNIT / 2), 1_900_000_000
        );
        vm.stopPrank();

        assertEq(
            lastOrderBody(),
            abi.encode(
                Wire.ORDER_VERSION,
                uint64(0),
                alice,
                Wire.ASSET_STABLE,
                // The coin the payer paid in: the vault's first.
                uint16(1),
                uint64(250 * UNIT),
                Wire.TO_BASKET,
                BETA,
                bytes32(uint256(uint160(bob))),
                address(0),
                uint64(UNIT / 2),
                uint64(1_900_000_000)
            )
        );
    }

    function test_ACreditOfSharesIsMintedAtTheRateTheHubReports() public {
        mintShares(alice, 10 * UNIT, 1e18);
        assertEq(beta.balanceOf(alice), 10 * UNIT);
        assertEq(beta.principalOf(alice), 10 * UNIT);

        // The stake earned: a share is worth 1.05 TAO now. The number of shares stands
        // still, and what they are worth grows.
        mintShares(bob, 20 * UNIT, 1.05e18);
        assertEq(beta.rate(), 1.05e18);
        assertEq(beta.balanceOf(alice), 10 * UNIT);
        assertEq(beta.convertToAssets(beta.balanceOf(alice)), 10.5e9);
        assertEq(beta.principalOf(bob), 21 * UNIT);
        assertEq(beta.totalSupply(), 30 * UNIT);
    }

    function test_ACreditForABasketThatIsNotThereYetWaits() public {
        bytes memory body =
            creditBody(hubNonce, Wire.ASSET_BASKET, 9, alice, UNIT, false, 0, false, 1e18);
        vm.expectRevert(abi.encodeWithSelector(Portal.NoSuchBasket.selector, 9));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertFalse(portal.processed(hubNonce));

        hubNonce++;
        BasketToken ninth = registerBasket(9, "Ninth", "NINE");
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertEq(ninth.balanceOf(alice), UNIT);
    }

    /// Burning shares sends the hub an order that sells them: for canonical TAO, for the
    /// stablecoin, or for TAO or tUSD at an account on Bittensor.
    function test_SellingSharesBurnsThemAndSendsAnOrderForEachPayout() public {
        mintShares(alice, 40 * UNIT, 1e18);
        bytes32 account = keccak256("an account on Bittensor");
        Wire.Destination[4] memory payouts = [
            toTao(alice),
            toStable(alice),
            Wire.Destination(Wire.TO_NATIVE_TAO, 0, account, address(0)),
            Wire.Destination(Wire.TO_NATIVE_TUSD, 0, account, address(0))
        ];
        for (uint64 i = 0; i < payouts.length; ++i) {
            vm.prank(alice);
            uint64 nonce = beta.sell(uint64(10 * UNIT), payouts[i], uint64(9 * UNIT), 1_900_000_000);
            assertEq(nonce, i);
            Wire.Order memory order = lastOrder();
            assertEq(order.payer, alice);
            assertEq(order.source, Wire.ASSET_BASKET);
            assertEq(order.sourceNetuid, BETA);
            assertEq(order.amount, 10 * UNIT);
            assertEq(order.destination, payouts[i].kind);
            assertEq(order.recipient, payouts[i].recipient);
            assertEq(order.minOut, 9 * UNIT);
        }
        assertEq(beta.balanceOf(alice), 0);
        assertEq(beta.totalSupply(), 0);
        // Nothing of alice's is left to sell, and the portal takes no order from her.
        vm.prank(alice);
        vm.expectRevert();
        beta.sell(1, toTao(alice), 0, type(uint64).max);
    }

    /// A basket is sold for the stablecoin, TAO or tUSD. The hub takes no order that
    /// trades it for another token or for credits, so the portal burns nothing for one.
    function test_SharesAreNotTradedForATokenOrForCredits() public {
        mintShares(alice, 10 * UNIT, 1e18);
        vm.startPrank(alice);
        vm.expectRevert(Portal.SameAsset.selector);
        beta.sell(uint64(UNIT), toBasket(BETA, alice), 0, type(uint64).max);
        // Another basket, the alpha token of the subnet of the same number, and credits.
        // The code of credits as a destination is the code of the basket as an asset:
        // the two are not confused.
        vm.expectRevert(Portal.NoSuchRoute.selector);
        beta.sell(uint64(UNIT), toBasket(8, alice), 0, type(uint64).max);
        vm.expectRevert(Portal.NoSuchRoute.selector);
        beta.sell(uint64(UNIT), toAlpha(BETA, alice), 0, type(uint64).max);
        vm.expectRevert(Portal.NoSuchRoute.selector);
        beta.sell(uint64(UNIT), toCredits(BETA, keccak256("service"), alice), 0, type(uint64).max);
        vm.stopPrank();
        assertEq(ordersSent(), 0);
        assertEq(beta.balanceOf(alice), 10 * UNIT);

        // Nor does an alpha token buy a basket. It still buys another alpha token.
        AlphaToken alpha = registerToken(BETA, "Seven", "SEVEN");
        registerToken(8, "Eight", "EIGHT");
        credit(Wire.ASSET_ALPHA, BETA, alice, uint64(5 * UNIT), 1e18);
        vm.startPrank(alice);
        vm.expectRevert(Portal.NoSuchRoute.selector);
        alpha.sell(uint64(UNIT), toBasket(BETA, alice), 0, type(uint64).max);
        alpha.sell(uint64(UNIT), toAlpha(8, alice), 0, type(uint64).max);
        vm.stopPrank();
        assertEq(ordersSent(), 1);
    }

    /// The hub could not settle a sale: the shares return at the rate on record.
    function test_ARefundedSaleMintsTheSharesBack() public {
        mintShares(alice, 10 * UNIT, 1.05e18);
        vm.prank(alice);
        uint64 nonce = beta.sell(uint64(4 * UNIT), toStable(alice), 0, type(uint64).max);
        assertEq(beta.balanceOf(alice), 6 * UNIT);

        mailbox.deliver(
            portal,
            HUB_DOMAIN,
            GATEWAY,
            creditBody(
                hubNonce++, Wire.ASSET_BASKET, BETA, alice, uint64(4 * UNIT), true, nonce, true, 0
            )
        );
        assertEq(beta.balanceOf(alice), 10 * UNIT);
        assertEq(beta.rate(), 1.05e18);
    }

    function test_OnlyThePortalMintsAndOnlyAHolderSells() public {
        vm.prank(stranger);
        vm.expectRevert(RailsToken.OnlyPortal.selector);
        beta.mint(stranger, 1, 1e18, 0);
        vm.prank(stranger);
        vm.expectRevert(RailsToken.OnlyPortal.selector);
        beta.initialize(BETA, "x", "X");
        // A contract that is not a token of this portal sends no order.
        vm.prank(stranger);
        vm.expectRevert(abi.encodeWithSelector(Portal.NotACanonicalToken.selector, stranger));
        portal.sold(stranger, 1, toTao(stranger), 0, type(uint64).max);
    }
}
