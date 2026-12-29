// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {
    PausableUpgradeable
} from "@openzeppelin/contracts-upgradeable/utils/PausableUpgradeable.sol";
import {ERC1967Proxy} from "@openzeppelin/contracts/proxy/ERC1967/ERC1967Proxy.sol";
import {SafeCast} from "@openzeppelin/contracts/utils/math/SafeCast.sol";

import {Portal} from "../src/Portal.sol";
import {RailsIsm} from "../src/RailsIsm.sol";
import {RateLimit} from "../src/RateLimit.sol";
import {Wire} from "../src/Wire.sol";
import {IAmlOracle} from "../src/interfaces/IAmlOracle.sol";
import {MockStable} from "../src/mocks/MockStable.sol";
import {AlphaToken} from "../src/tokens/AlphaToken.sol";
import {Fixture} from "./Fixture.sol";

contract PortalTest is Fixture {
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
    event RegistryMismatch(uint16 indexed netuid, address listed, address token);
    event StablePaid(address indexed to, uint256 amount, uint256 stillOwed);

    // ---------------------------------------------------------------- orders

    function test_ADepositBecomesTheOrderTheHubReads() public {
        stable.mint(alice, 250 * USDC);
        vm.startPrank(alice);
        stable.approve(address(vault), 250 * USDC);
        uint64 nonce = vault.deposit(
            address(stable),
            250 * USDC,
            toCredits(51, keccak256("service"), bob),
            uint64(240 * UNIT),
            1_900_000_000
        );
        vm.stopPrank();

        assertEq(nonce, 0);
        assertEq(portal.nextOrder(), 1);
        bytes memory body = lastOrderBody();
        assertEq(
            body,
            abi.encode(
                Wire.ORDER_VERSION,
                uint64(0),
                alice,
                Wire.ASSET_STABLE,
                // The coin the payer paid in: the vault's first.
                uint16(1),
                uint64(250 * UNIT),
                Wire.TO_CREDITS,
                uint16(51),
                keccak256("service"),
                bob,
                uint64(240 * UNIT),
                uint64(1_900_000_000)
            )
        );
        assertEq(body.length, 384);
    }

    function test_OrdersAreNumberedInSequence() public {
        for (uint64 i = 0; i < 5; ++i) {
            assertEq(deposit(alice, 10 * USDC, toTao(alice)), i);
            assertEq(lastOrder().nonce, i);
        }
        assertEq(ordersSent(), 5);
    }

    function test_OnlyTheVaultAndTheTokensSendOrders() public {
        Wire.Destination memory destination = toTao(alice);
        for (uint256 i = 0; i < 5; ++i) {
            address caller = [alice, guardian, multisig, address(timelock), address(tao)][i];
            vm.prank(caller);
            vm.expectRevert(Portal.OnlyVault.selector);
            portal.deposited(alice, 1, 100 * UNIT, destination, 0, type(uint64).max);
        }
        for (uint256 i = 0; i < 5; ++i) {
            address caller = [alice, guardian, multisig, address(timelock), address(vault)][i];
            vm.prank(caller);
            vm.expectRevert(abi.encodeWithSelector(Portal.NotACanonicalToken.selector, caller));
            portal.sold(alice, 100, destination, 0, type(uint64).max);
        }
        assertEq(ordersSent(), 0);
    }

    function test_AnOrderOfNothingOrForItsOwnAssetIsRefused() public {
        stable.mint(alice, 100 * USDC);
        vm.startPrank(alice);
        stable.approve(address(vault), 100 * USDC);
        vm.expectRevert(Portal.SameAsset.selector);
        vault.deposit(address(stable), 100 * USDC, toStable(alice), 0, type(uint64).max);
        vm.expectRevert(abi.encodeWithSelector(Wire.UnknownDestination.selector, 9));
        vault.deposit(
            address(stable),
            100 * USDC,
            Wire.Destination(9, 0, bytes32(0), address(0)),
            0,
            type(uint64).max
        );
        vm.stopPrank();
        assertEq(stable.balanceOf(alice), 100 * USDC);
    }

    function test_AnAmountBeyondTheHubsRangeIsRefused() public {
        uint256 tooMuch = uint256(type(uint64).max) / 1000 + 1;
        stable.mint(alice, tooMuch);
        vm.startPrank(alice);
        stable.approve(address(vault), tooMuch);
        vm.expectRevert(
            abi.encodeWithSelector(
                SafeCast.SafeCastOverflowedUintDowncast.selector, 64, tooMuch * 1000
            )
        );
        vault.deposit(address(stable), tooMuch, toTao(alice), 0, type(uint64).max);
        vm.stopPrank();
    }

    function test_ADepositAndASaleTakeNoCoin() public {
        credit(Wire.ASSET_TAO, 0, alice, 5 * UNIT, 0);
        stable.mint(alice, 50 * USDC);
        vm.deal(alice, 1 ether);
        vm.startPrank(alice);
        stable.approve(address(vault), 50 * USDC);
        (bool took,) = address(vault).call{value: 1}(
            abi.encodeCall(
                vault.deposit, (address(stable), 50 * USDC, toTao(alice), 0, type(uint64).max)
            )
        );
        assertFalse(took);
        (took,) = address(tao).call{value: 1}(
            abi.encodeCall(tao.sell, (uint64(UNIT), toStable(alice), 0, type(uint64).max))
        );
        assertFalse(took);
        vm.stopPrank();
        assertEq(alice.balance, 1 ether);
    }

    // ---------------------------------------------------------------- start

    function test_APortalTakesNoOrderUntilTheHubStartsIt() public {
        Portal born = _bornPortal();
        assertFalse(born.started());
        vm.prank(address(vault));
        vm.expectRevert(Portal.NotStarted.selector);
        born.deposited(alice, 1, UNIT, toTao(alice), 0, type(uint64).max);
        // Only the hub starts it.
        vm.expectRevert(Portal.OnlyMailbox.selector);
        born.handle(HUB_DOMAIN, GATEWAY, abi.encode(Wire.KIND_START, uint64(0)));
        mailbox.deliver(born, HUB_DOMAIN, GATEWAY, abi.encode(Wire.KIND_START, uint64(0)));
        assertTrue(born.started());
    }

    function test_TheValidatorSetChangesBeforeTheStart() public {
        Portal born = _bornPortal();
        RailsIsm ism = RailsIsm(born.interchainSecurityModule());
        address[] memory next = new address[](2);
        next[0] = makeAddr("v1");
        next[1] = makeAddr("v2");
        mailbox.deliver(
            born,
            HUB_DOMAIN,
            GATEWAY,
            abi.encode(Wire.KIND_VALIDATOR_SET, uint64(4), uint32(2), uint32(2), next)
        );
        assertFalse(born.started());
        // The old set signs messages up to the change, the new one those after it.
        assertEq(ism.validatorsFor(4).epoch, 1);
        assertEq(ism.validatorsFor(5).epoch, 2);
        assertEq(ism.validatorsFor(5).validators[1], next[1]);
        assertEq(ism.current().threshold, 2);
        // Nobody else changes the set.
        vm.expectRevert(RailsIsm.OnlyPortal.selector);
        ism.setValidators(9, 3, 1, next);
    }

    function _bornPortal() internal returns (Portal born) {
        address proxy = vm.computeCreateAddress(address(this), vm.getNonce(address(this)) + 2);
        address[] memory validators = new address[](1);
        validators[0] = makeAddr("v0");
        RailsIsm ism = new RailsIsm(proxy, bytes32(0), 1, 1, validators);
        Portal implementation = new Portal();
        born = Portal(
            payable(address(
                    new ERC1967Proxy(
                        address(implementation),
                        abi.encodeCall(
                            Portal.initialize,
                            (
                                address(timelock),
                                guardian,
                                mailbox,
                                address(ism),
                                HUB_DOMAIN,
                                GATEWAY,
                                vault,
                                initialCeiling(),
                                initialLabel(),
                                new IAmlOracle[](0)
                            )
                        )
                    )
                ))
        );
        assertEq(address(born), proxy);
    }

    // ---------------------------------------------------------------- AML

    function test_AListedPayerSendsNoOrder() public {
        sanctions.setListed(alice, true);
        stable.mint(alice, 50 * USDC);
        vm.startPrank(alice);
        stable.approve(address(vault), 50 * USDC);
        vm.expectRevert(abi.encodeWithSelector(Portal.Sanctioned.selector, alice));
        vault.deposit(address(stable), 50 * USDC, toTao(alice), 0, type(uint64).max);
        vm.stopPrank();
        assertEq(stable.balanceOf(alice), 50 * USDC);
    }

    function test_AnOrderForAListedRecipientOrBeneficiaryIsRefused() public {
        sanctions.setListed(bob, true);
        stable.mint(alice, 100 * USDC);
        vm.startPrank(alice);
        stable.approve(address(vault), 100 * USDC);
        vm.expectRevert(abi.encodeWithSelector(Portal.Sanctioned.selector, bob));
        vault.deposit(address(stable), 50 * USDC, toTao(bob), 0, type(uint64).max);
        vm.expectRevert(abi.encodeWithSelector(Portal.Sanctioned.selector, bob));
        vault.deposit(
            address(stable), 50 * USDC, toCredits(1, bytes32(uint256(7)), bob), 0, type(uint64).max
        );
        vm.stopPrank();
        assertEq(stable.balanceOf(alice), 100 * USDC);
    }

    function test_WhatTheHubPaysAListedAddressIsFrozenForGood() public {
        deposit(alice, 100 * USDC, toTao(alice));
        sanctions.setListed(bob, true);
        refundOrder(0, bob, 60 * UNIT);
        credit(Wire.ASSET_TAO, 0, bob, 2 * UNIT, 0);
        assertEq(stable.balanceOf(bob), 0);
        assertEq(tao.balanceOf(bob), 0);
        assertEq(portal.owed(bob), 0);
        assertEq(portal.frozen(bob, uint256(Wire.ASSET_STABLE) << 16), 60 * UNIT);
        assertEq(portal.frozen(bob, uint256(Wire.ASSET_TAO) << 16), 2 * UNIT);
        // The vault keeps the frozen dollars: no sweep takes them.
        assertEq(portal.liabilities(), 100 * UNIT);
        assertEq(vault.surplus(), 0);
        // Unlisting releases nothing.
        sanctions.setListed(bob, false);
        portal.claim(bob, 0);
        assertEq(stable.balanceOf(bob), 0);
    }

    function test_TheOwnerReleasesFrozenFundsAfterTheDelay() public {
        address carol = makeAddr("carol");
        deposit(alice, 100 * USDC, toTao(alice));
        sanctions.setListed(bob, true);
        refundOrder(0, bob, 60 * UNIT);
        credit(Wire.ASSET_TAO, 0, bob, 2 * UNIT, 0);
        uint256 stableKey = uint256(Wire.ASSET_STABLE) << 16;
        uint256 taoKey = uint256(Wire.ASSET_TAO) << 16;
        // Only the owner schedules, and only the owner releases.
        vm.expectRevert();
        portal.scheduleRelease(bob, stableKey, carol, 60 * UNIT);
        vm.startPrank(address(timelock));
        portal.scheduleRelease(bob, stableKey, carol, 60 * UNIT);
        portal.scheduleRelease(bob, taoKey, carol, 2 * UNIT);
        uint256 at = block.timestamp + portal.RELEASE_DELAY();
        vm.expectRevert(abi.encodeWithSelector(Portal.ReleaseNotReady.selector, at));
        portal.release(bob, stableKey, carol, 60 * UNIT);
        vm.stopPrank();
        // The guardian cancels the release of the TAO.
        bytes32 taoRelease = portal.releaseId(bob, taoKey, carol, 2 * UNIT);
        vm.prank(guardian);
        portal.cancelRelease(taoRelease);
        vm.warp(at);
        vm.startPrank(address(timelock));
        // A cancelled release, or one that was never scheduled, does not go.
        vm.expectRevert(abi.encodeWithSelector(Portal.ReleaseNotReady.selector, 0));
        portal.release(bob, taoKey, carol, 2 * UNIT);
        vm.expectRevert(abi.encodeWithSelector(Portal.ReleaseNotReady.selector, 0));
        portal.release(bob, stableKey, carol, 61 * UNIT);
        portal.release(bob, stableKey, carol, 60 * UNIT);
        // Once only.
        vm.expectRevert(abi.encodeWithSelector(Portal.ReleaseNotReady.selector, 0));
        portal.release(bob, stableKey, carol, 60 * UNIT);
        vm.stopPrank();
        assertEq(stable.balanceOf(carol), 60 * USDC);
        assertEq(portal.frozen(bob, stableKey), 0);
        assertEq(portal.totalFrozen(), 0);
        assertEq(portal.frozen(bob, taoKey), 2 * UNIT);
        assertEq(portal.liabilities(), 40 * UNIT);
        // The TAO goes once scheduled again, to an account that is not listed.
        vm.startPrank(address(timelock));
        portal.scheduleRelease(bob, taoKey, bob, 2 * UNIT);
        vm.warp(block.timestamp + portal.RELEASE_DELAY());
        vm.expectRevert(abi.encodeWithSelector(Portal.Sanctioned.selector, bob));
        portal.release(bob, taoKey, bob, 2 * UNIT);
        portal.scheduleRelease(bob, taoKey, carol, 2 * UNIT);
        vm.warp(block.timestamp + portal.RELEASE_DELAY());
        portal.release(bob, taoKey, carol, 2 * UNIT);
        vm.stopPrank();
        assertEq(tao.balanceOf(carol), 2 * UNIT);
        assertEq(portal.frozen(bob, taoKey), 0);
    }

    function test_ADebtOfARecipientListedLaterIsFrozen() public {
        deposit(alice, 250 * USDC, toTao(alice));
        vm.prank(guardian);
        vault.pause();
        credit(Wire.ASSET_STABLE, 0, bob, 100 * UNIT, 0);
        assertEq(portal.owed(bob), 100 * UNIT);
        timelocked(address(vault), abi.encodeCall(vault.unpause, ()));
        // Listed before it claims: the debt is frozen, and the owner can release it.
        sanctions.setListed(bob, true);
        assertEq(portal.claim(bob, 0), 0);
        assertEq(portal.owed(bob), 0);
        assertEq(portal.totalOwed(), 0);
        assertEq(portal.frozen(bob, uint256(Wire.ASSET_STABLE) << 16), 100 * UNIT);
        assertEq(portal.totalFrozen(), 100 * UNIT);
        assertEq(portal.liabilities(), 250 * UNIT);
        // Never to no one.
        vm.startPrank(address(timelock));
        portal.scheduleRelease(bob, 0, address(0), 100 * UNIT);
        vm.warp(block.timestamp + portal.RELEASE_DELAY());
        vm.expectRevert(abi.encodeWithSelector(Portal.Sanctioned.selector, address(0)));
        portal.release(bob, 0, address(0), 100 * UNIT);
        vm.stopPrank();
    }

    function test_AnOracleThatCannotAnswerStopsTheBridge() public {
        sanctions.setBroken(true);
        stable.mint(alice, 50 * USDC);
        vm.startPrank(alice);
        stable.approve(address(vault), 50 * USDC);
        vm.expectRevert();
        vault.deposit(address(stable), 50 * USDC, toTao(alice), 0, type(uint64).max);
        vm.stopPrank();
        vm.expectRevert();
        credit(Wire.ASSET_TAO, 0, bob, UNIT, 0);
        sanctions.setBroken(false);
        credit(Wire.ASSET_TAO, 0, bob, UNIT, 0);
        assertEq(tao.balanceOf(bob), UNIT);
    }

    function test_OnlyTheOwnerSetsTheOracles() public {
        IAmlOracle[] memory none = new IAmlOracle[](0);
        vm.prank(stranger);
        vm.expectRevert();
        portal.setAmlOracles(none);
        timelocked(address(portal), abi.encodeCall(portal.setAmlOracles, (none)));
        assertEq(portal.amlOracleCount(), 0);
    }

    function test_AnOrderForTheZeroAddressIsRefused() public {
        stable.mint(alice, 100 * USDC);
        vm.startPrank(alice);
        stable.approve(address(vault), 100 * USDC);
        vm.expectRevert(Wire.NoRecipient.selector);
        vault.deposit(address(stable), 100 * USDC, toTao(address(0)), 0, type(uint64).max);
        vm.stopPrank();
        assertEq(stable.balanceOf(alice), 100 * USDC);
    }

    // ---------------------------------------------------------------- the hub's answers

    function test_ACreditOfTheStablecoinIsReleasedFromTheVault() public {
        deposit(alice, 250 * USDC, toTao(alice));

        vm.expectEmit(address(portal));
        emit Credited(0, bob, Wire.ASSET_STABLE, 0, uint64(99 * UNIT + 999), true, 0, true);
        mailbox.deliver(
            portal,
            HUB_DOMAIN,
            GATEWAY,
            creditBody(0, Wire.ASSET_STABLE, 0, bob, uint64(99 * UNIT + 999), true, 0, true, 0)
        );

        // The hub's 9 decimals are cut to the stablecoin's 6. The dust stays in the vault.
        assertEq(stable.balanceOf(bob), 99 * USDC);
        assertEq(vault.holdings(), 151 * UNIT);
        assertTrue(portal.processed(0));
    }

    function test_ACreditOfATokenIsMinted() public {
        AlphaToken chutes = registerToken(CHUTES, "Chutes", "CHUTES");
        credit(Wire.ASSET_TAO, 0, alice, 7 * UNIT, 0);
        credit(Wire.ASSET_ALPHA, CHUTES, bob, 20 * UNIT, 1.25e18);
        assertEq(tao.balanceOf(alice), 7 * UNIT);
        assertEq(chutes.balanceOf(bob), 20 * UNIT);
        assertEq(chutes.rate(), 1.25e18);
    }

    function test_TheHubCreatesAnAlphaTokenWhereThePortalPutsIt() public {
        address expected = portal.alphaTokenAddress(CHUTES);
        assertEq(expected.code.length, 0);

        vm.expectEmit(address(portal));
        emit TokenCreated(CHUTES, expected, "Chutes", "CHUTES");
        AlphaToken chutes = registerToken(CHUTES, "Chutes", "CHUTES");

        assertEq(address(chutes), expected);
        assertEq(address(chutes.portal()), address(portal));
        // Each subnet has its own token.
        AlphaToken lium = registerToken(51, "lium.io", "LIUM");
        assertTrue(address(lium) != address(chutes));
        assertEq(address(lium), portal.alphaTokenAddress(51));
        assertEq(lium.symbol(), "LIUM");
    }

    function test_AWrongListingInTheHubIsReportedAndDoesNotStopTheToken() public {
        address expected = portal.alphaTokenAddress(CHUTES);
        vm.expectEmit(address(portal));
        emit TokenCreated(CHUTES, expected, "Chutes", "CHUTES");
        vm.expectEmit(address(portal));
        emit RegistryMismatch(CHUTES, address(0xBAD), expected);
        mailbox.deliver(
            portal,
            HUB_DOMAIN,
            GATEWAY,
            abi.encode(
                Wire.KIND_REGISTER_TOKEN, hubNonce++, CHUTES, address(0xBAD), "Chutes", "CHUTES"
            )
        );
        credit(Wire.ASSET_ALPHA, CHUTES, alice, UNIT, 1e18);
        assertEq(portal.alphaTokens(CHUTES).balanceOf(alice), UNIT);
    }

    function renameBody(uint64 nonce, uint16 netuid, string memory name)
        internal
        pure
        returns (bytes memory)
    {
        return abi.encode(Wire.KIND_RENAME_TOKEN, nonce, netuid, name);
    }

    function test_ATokenTakesTheNameItsSubnetPublishes() public {
        AlphaToken chutes = registerToken(CHUTES, "Subnet 64", "SN64");
        uint64 nonce = hubNonce++;
        vm.expectEmit(address(portal));
        emit TokenRenamed(CHUTES, "Chutes");
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, renameBody(nonce, CHUTES, "Chutes"));
        assertEq(chutes.name(), "Chutes");
        // The symbol stays.
        assertEq(chutes.symbol(), "SN64");
        assertTrue(portal.processed(nonce));
    }

    function test_AnOlderNameThatArrivesLateIsIgnored() public {
        AlphaToken chutes = registerToken(CHUTES, "Subnet 64", "SN64");
        uint64 older = hubNonce++;
        uint64 newer = hubNonce++;
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, renameBody(newer, CHUTES, "Chutes"));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, renameBody(older, CHUTES, "Old"));
        assertEq(chutes.name(), "Chutes");
        assertTrue(portal.processed(older));
    }

    function test_ANameForATokenThatIsNotThereYetWaits() public {
        uint64 nonce = hubNonce++;
        vm.expectRevert(abi.encodeWithSelector(Portal.NoSuchToken.selector, CHUTES));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, renameBody(nonce, CHUTES, "Chutes"));
        assertFalse(portal.processed(nonce));
    }

    function test_OnlyThePortalRenamesAToken() public {
        AlphaToken chutes = registerToken(CHUTES, "Chutes", "CHUTES");
        vm.expectRevert();
        chutes.rename("Mine");
    }

    function test_ATokenIsCreatedOnce() public {
        registerToken(CHUTES, "Chutes", "CHUTES");
        vm.expectRevert(abi.encodeWithSelector(Portal.TokenExists.selector, CHUTES));
        mailbox.deliver(
            portal,
            HUB_DOMAIN,
            GATEWAY,
            abi.encode(Wire.KIND_REGISTER_TOKEN, hubNonce, CHUTES, address(0), "Again", "AGAIN")
        );
    }

    function test_ACreditForATokenThatIsNotThereYetWaits() public {
        bytes memory body =
            creditBody(1, Wire.ASSET_ALPHA, CHUTES, alice, UNIT, false, 0, false, 1e18);
        // The transport delivered the credit before the token's registration.
        vm.expectRevert(abi.encodeWithSelector(Portal.NoSuchToken.selector, CHUTES));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertFalse(portal.processed(1));

        registerToken(CHUTES, "Chutes", "CHUTES");
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertEq(portal.alphaTokens(CHUTES).balanceOf(alice), UNIT);
    }

    function test_OnlyTheTransportDeliversAndOnlyFromTheHub() public {
        bytes memory body = creditBody(0, Wire.ASSET_TAO, 0, alice, UNIT, false, 0, false, 0);
        for (uint256 i = 0; i < 4; ++i) {
            address caller = [alice, guardian, multisig, address(timelock)][i];
            vm.prank(caller);
            vm.expectRevert(Portal.OnlyMailbox.selector);
            portal.handle(HUB_DOMAIN, GATEWAY, body);
        }
        // The right transport, another chain or another sender.
        vm.expectRevert(abi.encodeWithSelector(Portal.NotTheHub.selector, 1, GATEWAY));
        mailbox.deliver(portal, 1, GATEWAY, body);
        bytes32 other = bytes32(uint256(0xBAD));
        vm.expectRevert(abi.encodeWithSelector(Portal.NotTheHub.selector, HUB_DOMAIN, other));
        mailbox.deliver(portal, HUB_DOMAIN, other, body);
        assertEq(tao.totalSupply(), 0);
    }

    function test_AMessageOfTheHubIsCarriedOutOnce() public {
        bytes memory body = creditBody(4, Wire.ASSET_TAO, 0, alice, UNIT, false, 0, false, 0);
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        vm.expectRevert(abi.encodeWithSelector(Portal.AlreadyProcessed.selector, 4));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertEq(tao.balanceOf(alice), UNIT);
        // Messages need not arrive in order.
        mailbox.deliver(
            portal,
            HUB_DOMAIN,
            GATEWAY,
            creditBody(2, Wire.ASSET_TAO, 0, alice, UNIT, false, 0, false, 0)
        );
        assertEq(tao.balanceOf(alice), 2 * UNIT);
    }

    event BasketComposition(uint64 indexed nonce, bytes body);

    function test_TheCompositionOfABasketIsToldInAnEvent() public {
        Wire.Constituent[] memory validators = new Wire.Constituent[](2);
        validators[0] = Wire.Constituent(bytes32(uint256(1)), 600_000);
        validators[1] = Wire.Constituent(bytes32(uint256(2)), 400_000);
        uint64 nonce = hubNonce++;
        bytes memory body = Wire.encodeBasket(nonce, uint16(3), validators);
        vm.expectEmit(address(portal));
        emit BasketComposition(nonce, body);
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertTrue(portal.processed(nonce));
        // Three words, then 36 bytes a validator: as the hub packs it.
        assertEq(body.length, 96 + 2 * 36);
        (uint64 decodedNonce, uint16 basket, Wire.Constituent[] memory decoded) =
            this.decodeBasket(body);
        assertEq(decodedNonce, nonce);
        assertEq(basket, 3);
        assertEq(decoded.length, 2);
        assertEq(decoded[0].hotkey, bytes32(uint256(1)));
        assertEq(decoded[1].weight, 400_000);
    }

    function decodeBasket(bytes calldata body)
        external
        pure
        returns (uint64 nonce, uint16 basket, Wire.Constituent[] memory validators)
    {
        return Wire.decodeBasket(body);
    }

    function test_AMessageThePortalDoesNotKnowIsRefused() public {
        vm.expectRevert(abi.encodeWithSelector(Portal.UnknownMessage.selector, 13));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, abi.encode(uint8(13), uint64(0)));
        vm.expectRevert(abi.encodeWithSelector(Portal.UnknownMessage.selector, 0));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, abi.encode(uint8(0), uint64(0)));
        vm.expectRevert(abi.encodeWithSelector(Portal.UnknownAsset.selector, 4));
        mailbox.deliver(
            portal, HUB_DOMAIN, GATEWAY, creditBody(0, 4, 0, alice, UNIT, false, 0, false, 0)
        );
        vm.expectRevert();
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, hex"");
    }

    function test_APaymentBeyondTheVaultsAllowanceIsPaidInParts() public {
        deposit(alice, 3_000_000 * USDC, toTao(alice));
        bytes memory body =
            creditBody(0, Wire.ASSET_STABLE, 0, bob, uint64(2_500_000 * UNIT), false, 0, false, 0);

        // The vault releases 1,000,000 a day. The hub's answer is carried out once: what
        // fits is paid now, and the rest is on record.
        vm.expectEmit(address(portal));
        emit StablePaid(bob, 1_000_000 * UNIT, 1_500_000 * UNIT);
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertTrue(portal.processed(0));
        assertEq(stable.balanceOf(bob), 1_000_000 * USDC);
        assertEq(portal.owed(bob), 1_500_000 * UNIT);
        assertEq(portal.totalOwed(), 1_500_000 * UNIT);

        // Nothing more fits now. Anyone asks again later, and only bob is paid.
        vm.prank(stranger);
        assertEq(portal.claim(bob, 0), 0);
        skip(12 hours);
        vm.prank(stranger);
        assertEq(portal.claim(bob, 0), 500_000 * UNIT);
        skip(1 days);
        assertEq(portal.claim(bob, 0), 1_000_000 * UNIT);
        assertEq(stable.balanceOf(bob), 2_500_000 * USDC);
        assertEq(portal.owed(bob), 0);
        assertEq(portal.totalOwed(), 0);
        // Nothing is owed: nothing is paid.
        skip(1 days);
        assertEq(portal.claim(bob, 0), 0);
        assertEq(vault.holdings(), 500_000 * UNIT);
    }

    /// Whatever the hub tells the portal to pay, and whenever somebody asks again, the
    /// payee has received exactly what the vault could release, what is paid and what is
    /// owed add up to the payment, and in the end the payee has all of it.
    function testFuzz_APaymentInPartsAddsUpToThePayment(uint256 amount, uint32[6] calldata waits)
        public
    {
        amount = bound(amount, 1, 5_000_000 * USDC);
        deposit(alice, 5_000_000 * USDC, toTao(alice));
        credit(Wire.ASSET_STABLE, 0, bob, SafeCast.toUint64(amount * 1000), 0);
        uint256 paid = stable.balanceOf(bob);
        assertEq(paid, amount < 1_000_000 * USDC ? amount : 1_000_000 * USDC);
        assertEq(paid * 1000 + portal.owed(bob), amount * 1000);

        for (uint256 i = 0; i < waits.length; ++i) {
            skip(bound(waits[i], 0, 2 days));
            uint256 owed = portal.owed(bob);
            uint256 available = vault.releasable();
            vm.prank(stranger);
            uint256 part = portal.claim(bob, 0);
            assertEq(part, owed <= available ? owed : available - available % 1000);
            paid += part / 1000;
            assertEq(stable.balanceOf(bob), paid);
            assertEq(paid * 1000 + portal.owed(bob), amount * 1000);
            assertEq(portal.totalOwed(), portal.owed(bob));
        }

        // The allowance refills in full in a day: five days pay the largest payment.
        for (uint256 i = 0; i < 5; ++i) {
            skip(1 days);
            portal.claim(bob, 0);
        }
        assertEq(portal.owed(bob), 0);
        assertEq(stable.balanceOf(bob), amount);
        assertEq(vault.holdings(), (5_000_000 * USDC - amount) * 1000);
    }

    function test_AStoppedVaultOwesWhatTheHubToldItToPay() public {
        deposit(alice, 250 * USDC, toTao(alice));
        vm.prank(guardian);
        vault.pause();

        // The answer is not lost and is not tried again and again: it is on record.
        credit(Wire.ASSET_STABLE, 0, bob, 100 * UNIT, 0);
        assertEq(stable.balanceOf(bob), 0);
        assertEq(portal.owed(bob), 100 * UNIT);
        assertEq(portal.claim(bob, 0), 0);

        timelocked(address(vault), abi.encodeCall(vault.unpause, ()));
        assertEq(portal.claim(bob, 0), 100 * UNIT);
        assertEq(stable.balanceOf(bob), 100 * USDC);
    }

    function test_ARecipientTheStablecoinBlocksHoldsNobodyElse() public {
        deposit(alice, 250 * USDC, toTao(alice));
        stable.setBlocked(bob, true);
        bytes memory toBob = creditBody(
            hubNonce++, Wire.ASSET_STABLE, 0, bob, uint64(100 * UNIT), false, 0, false, 0
        );

        // The stablecoin refuses the transfer. The answer is carried out all the same, so
        // that it leaves the hub's queue: bob is owed the payment, and it used none of the
        // vault's allowance.
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, toBob);
        assertTrue(portal.processed(0));
        assertEq(portal.owed(bob), 100 * UNIT);
        assertEq(vault.releasable(), 1_000_000 * UNIT);
        // Alice is paid as if nothing had happened.
        credit(Wire.ASSET_STABLE, 0, alice, 50 * UNIT, 0);
        assertEq(stable.balanceOf(alice), 50 * USDC);

        // When the stablecoin lets bob receive again, a claim pays him.
        stable.setBlocked(bob, false);
        assertEq(portal.claim(bob, 0), 100 * UNIT);
        assertEq(stable.balanceOf(bob), 100 * USDC);
        assertEq(portal.totalOwed(), 0);
    }

    function test_AClaimForABlockedAddressFails() public {
        deposit(alice, 3_000_000 * USDC, toTao(alice));
        credit(Wire.ASSET_STABLE, 0, bob, 1_500_000 * UNIT, 0);
        assertEq(portal.owed(bob), 500_000 * UNIT);
        skip(1 days);

        // The claim pays nothing, and the debt stays.
        stable.setBlocked(bob, true);
        assertEq(portal.claim(bob, 0), 0);
        assertEq(portal.owed(bob), 500_000 * UNIT);

        stable.setBlocked(bob, false);
        assertEq(portal.claim(bob, 0), 500_000 * UNIT);
    }

    // ---------------------------------------------------------------- pause

    function test_APausedPortalTakesNoOrderAndNoMessage() public {
        credit(Wire.ASSET_TAO, 0, alice, 5 * UNIT, 0);
        vm.prank(guardian);
        portal.pause();

        stable.mint(alice, 100 * USDC);
        vm.startPrank(alice);
        stable.approve(address(vault), 100 * USDC);
        vm.expectRevert(PausableUpgradeable.EnforcedPause.selector);
        vault.deposit(address(stable), 100 * USDC, toTao(alice), 0, type(uint64).max);
        vm.expectRevert(PausableUpgradeable.EnforcedPause.selector);
        tao.sell(uint64(UNIT), toStable(alice), 0, type(uint64).max);
        vm.stopPrank();
        // Nothing was taken.
        assertEq(stable.balanceOf(alice), 100 * USDC);
        assertEq(tao.balanceOf(alice), 5 * UNIT);

        // A message of the hub stays with the transport, which delivers it later.
        bytes memory body = creditBody(hubNonce, Wire.ASSET_TAO, 0, bob, UNIT, false, 0, false, 0);
        vm.expectRevert(PausableUpgradeable.EnforcedPause.selector);
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        timelocked(address(portal), abi.encodeCall(portal.unpause, ()));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertEq(tao.balanceOf(bob), UNIT);
    }

    function test_APausedPortalPaysNoDebt() public {
        deposit(alice, 3_000_000 * USDC, toTao(alice));
        credit(Wire.ASSET_STABLE, 0, bob, 1_500_000 * UNIT, 0);
        skip(1 days);
        vm.prank(guardian);
        portal.pause();

        vm.expectRevert(PausableUpgradeable.EnforcedPause.selector);
        portal.claim(bob, 0);
        assertEq(portal.owed(bob), 500_000 * UNIT);

        timelocked(address(portal), abi.encodeCall(portal.unpause, ()));
        assertEq(portal.claim(bob, 0), 500_000 * UNIT);
    }

    /// Whatever a payer deposits, the order carries that amount in 9 decimals, the vault
    /// holds it, and the portal holds nothing.
    function testFuzz_ADepositIsAnOrderForExactlyWhatWasLocked(uint256 amount, uint8 kind) public {
        amount = bound(amount, 1, 10_000_000_000 * USDC);
        kind = uint8(bound(kind, 1, 5));
        Wire.Destination memory destination = kind <= Wire.TO_ALPHA
            ? Wire.Destination(
                kind, kind == Wire.TO_ALPHA ? CHUTES : 0, bytes32(uint256(uint160(bob))), address(0)
            )
            : Wire.Destination(
                kind,
                kind == Wire.TO_CREDITS ? CHUTES : 0,
                keccak256("account"),
                kind == Wire.TO_CREDITS ? bob : address(0)
            );
        deposit(alice, amount, destination);
        Wire.Order memory order = lastOrder();
        assertEq(uint256(order.amount), amount * 1000);
        assertEq(order.destination, kind);
        assertEq(vault.holdings(), amount * 1000);
        assertEq(stable.balanceOf(address(portal)), 0);
    }
}

/// @notice A portal whose order limit is two: it holds two order slots.
contract PortalSlotsTest is Fixture {
    event OrderLimitRaised(uint64 indexed nonce, uint64 orderLimit);

    function initialOrderLimit() internal pure override returns (uint64) {
        return 2;
    }

    function test_EachOrderUsesASlot() public {
        assertEq(portal.orderLimit(), 2);
        assertEq(portal.orderSlots(), 2);
        deposit(alice, 100 * USDC, toTao(alice));
        assertEq(portal.orderSlots(), 1);
        deposit(alice, 100 * USDC, toCredits(51, keccak256("service"), alice));
        assertEq(portal.orderSlots(), 0);
        assertEq(portal.nextOrder(), 2);
        assertEq(portal.orderLimit(), 2);
    }

    function test_WithoutASlotThePortalTakesNoOrderAndThePayerKeepsTheFunds() public {
        // Alice holds canonical TAO, and the portal's two slots are used.
        mailbox.deliver(
            portal, HUB_DOMAIN, GATEWAY, creditBody(0, Wire.ASSET_TAO, alice, uint64(5 * UNIT), 0)
        );
        deposit(bob, 100 * USDC, toTao(bob));
        deposit(bob, 100 * USDC, toTao(bob));
        assertEq(portal.orderSlots(), 0);
        uint256 locked = vault.holdings();

        // The hub has not promised to answer another order. A deposit takes nothing.
        stable.mint(alice, 100 * USDC);
        vm.startPrank(alice);
        stable.approve(address(vault), 100 * USDC);
        vm.expectRevert(Portal.NoOrderSlot.selector);
        vault.deposit(address(stable), 100 * USDC, toTao(alice), 0, type(uint64).max);

        // A sale burns nothing.
        vm.expectRevert(Portal.NoOrderSlot.selector);
        tao.sell(uint64(UNIT), toStable(alice), 0, type(uint64).max);
        vm.stopPrank();

        assertEq(stable.balanceOf(alice), 100 * USDC);
        assertEq(vault.holdings(), locked);
        assertEq(tao.balanceOf(alice), 5 * UNIT);
        assertEq(portal.nextOrder(), 2);
        assertEq(ordersSent(), 2);
    }

    function test_TheHubsPaymentsBringTheOrderLimit() public {
        deposit(bob, 100 * USDC, toTao(bob));
        deposit(bob, 100 * USDC, toTao(bob));

        // The answer to the first order brings a limit of three: the portal takes one
        // more order.
        vm.expectEmit(address(portal));
        emit OrderLimitRaised(0, 3);
        mailbox.deliver(
            portal, HUB_DOMAIN, GATEWAY, creditBody(0, Wire.ASSET_TAO, bob, uint64(UNIT), 3)
        );
        assertEq(portal.orderSlots(), 1);
        deposit(bob, 100 * USDC, toTao(bob));
        assertEq(portal.orderSlots(), 0);

        // A payment can raise the limit by more than one, and one that brings the same
        // limit changes nothing.
        mailbox.deliver(
            portal, HUB_DOMAIN, GATEWAY, creditBody(1, Wire.ASSET_TAO, bob, uint64(UNIT), 6)
        );
        mailbox.deliver(
            portal, HUB_DOMAIN, GATEWAY, creditBody(2, Wire.ASSET_TAO, bob, uint64(UNIT), 6)
        );
        assertEq(portal.orderLimit(), 6);
        assertEq(portal.orderSlots(), 3);
        assertEq(tao.balanceOf(bob), 3 * UNIT);
    }

    function test_AMessageOfTheOrderLimitAloneIsCarriedOutOnce() public {
        bytes memory body = orderLimitBody(7, 7);
        vm.expectEmit(address(portal));
        emit OrderLimitRaised(7, 7);
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertEq(portal.orderSlots(), 7);

        // The transport cannot bring the same message again.
        vm.expectRevert(abi.encodeWithSelector(Portal.AlreadyProcessed.selector, 7));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        // A payment under the same number is refused too, with its limit.
        vm.expectRevert(abi.encodeWithSelector(Portal.AlreadyProcessed.selector, 7));
        mailbox.deliver(
            portal, HUB_DOMAIN, GATEWAY, creditBody(7, Wire.ASSET_TAO, bob, uint64(UNIT), 99)
        );
        assertEq(portal.orderLimit(), 7);
    }

    function test_ALimitThatIsSentAgainGivesNoSlotTwice() public {
        deposit(bob, 100 * USDC, toTao(bob));
        deposit(bob, 100 * USDC, toTao(bob));
        assertEq(portal.orderSlots(), 0);

        // The hub raised its limit to five and wrote it in message 0, which does not
        // arrive. It says the same limit in message 1: the portal holds three slots.
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, orderLimitBody(1, 5));
        assertEq(portal.orderSlots(), 3);

        // Message 0 arrives late. The portal has what it says already.
        vm.recordLogs();
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, orderLimitBody(0, 5));
        assertEq(vm.getRecordedLogs().length, 0);
        assertTrue(portal.processed(0));
        assertEq(portal.orderLimit(), 5);
        assertEq(portal.orderSlots(), 3);

        // The portal takes three orders on it, and no fourth.
        for (uint256 i = 0; i < 3; i++) {
            deposit(bob, 100 * USDC, toTao(bob));
        }
        stable.mint(bob, 100 * USDC);
        vm.startPrank(bob);
        stable.approve(address(vault), 100 * USDC);
        vm.expectRevert(Portal.NoOrderSlot.selector);
        vault.deposit(address(stable), 100 * USDC, toTao(bob), 0, type(uint64).max);
        vm.stopPrank();
        assertEq(portal.nextOrder(), 5);
    }

    function test_AnOlderLimitThatArrivesLateTakesNoSlotBack() public {
        // The hub's messages arrive newest first: limits of nine, five and three.
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, orderLimitBody(2, 9));
        assertEq(portal.orderLimit(), 9);
        mailbox.deliver(
            portal, HUB_DOMAIN, GATEWAY, creditBody(1, Wire.ASSET_TAO, bob, uint64(UNIT), 5)
        );
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, orderLimitBody(0, 3));
        // The payment was made, and the limit is the highest of the three.
        assertEq(tao.balanceOf(bob), UNIT);
        assertEq(portal.orderLimit(), 9);
        assertEq(portal.orderSlots(), 9);
    }

    function test_APaymentTheStablecoinRefusesStillBringsItsLimit() public {
        deposit(alice, 100 * USDC, toTao(alice));
        deposit(alice, 100 * USDC, toTao(alice));
        assertEq(portal.orderSlots(), 0);

        // The hub's next message pays the stablecoin to an address that the issuer
        // blocks, and brings a limit of four. The stablecoin refuses the transfer: the
        // payment waits for a claim, and the message, with its limit, is carried out.
        stable.setBlocked(bob, true);
        bytes memory toBob = creditBody(0, Wire.ASSET_STABLE, bob, uint64(50 * UNIT), 4);
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, toBob);
        assertEq(portal.owed(bob), 50 * UNIT);
        assertEq(portal.orderSlots(), 2);

        // A later message of the hub says the limit as it is then.
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, orderLimitBody(1, 4));
        assertEq(portal.orderSlots(), 2);
        deposit(alice, 100 * USDC, toTao(alice));
        assertEq(portal.orderSlots(), 1);
    }

    function test_OnlyTheHubSetsTheOrderLimit() public {
        bytes memory body = orderLimitBody(0, 5);
        vm.prank(alice);
        vm.expectRevert(Portal.OnlyMailbox.selector);
        portal.handle(HUB_DOMAIN, GATEWAY, body);

        bytes32 other = bytes32(uint256(0xBAD));
        vm.expectRevert(abi.encodeWithSelector(Portal.NotTheHub.selector, HUB_DOMAIN, other));
        mailbox.deliver(portal, HUB_DOMAIN, other, body);
        assertEq(portal.orderLimit(), 2);
    }

    function test_APaymentThatCannotBeMadeYetBringsItsLimitWhenItIsMade() public {
        // A payment of an alpha token arrives before the token exists. The portal refuses
        // it whole, limit and all, and the transport delivers it again.
        bytes memory body = abi.encode(
            Wire.KIND_CREDIT,
            uint64(1),
            Wire.ASSET_ALPHA,
            CHUTES,
            alice,
            uint64(UNIT),
            false,
            uint64(0),
            false,
            uint128(1e18),
            uint64(6)
        );
        vm.expectRevert(abi.encodeWithSelector(Portal.NoSuchToken.selector, CHUTES));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertEq(portal.orderSlots(), 2);

        registerToken(CHUTES, "Chutes", "CHUTES");
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertEq(portal.orderSlots(), 6);
    }

    /// The hub's limits arrive in any order and any number of times. The portal holds
    /// the highest of them, and its slots are the orders below it that it has not sent.
    function testFuzz_ThePortalKeepsTheHighestLimitItHasSeen(uint64[6] memory limits, uint8 orders)
        public
    {
        orders = uint8(bound(orders, 0, 2));
        for (uint256 i = 0; i < orders; i++) {
            deposit(alice, 100 * USDC, toTao(alice));
        }
        uint64 highest = 2;
        for (uint256 i = 0; i < limits.length; i++) {
            // forge-lint: disable-next-line(unsafe-typecast)
            mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, orderLimitBody(uint64(i), limits[i]));
            if (limits[i] > highest) highest = limits[i];
            assertEq(portal.orderLimit(), highest);
            assertEq(portal.orderSlots(), highest - orders);
        }
    }
}
