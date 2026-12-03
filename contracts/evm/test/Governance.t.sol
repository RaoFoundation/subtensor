// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {
    OwnableUpgradeable
} from "@openzeppelin/contracts-upgradeable/access/OwnableUpgradeable.sol";
import {Initializable} from "@openzeppelin/contracts-upgradeable/proxy/utils/Initializable.sol";
import {TimelockController} from "@openzeppelin/contracts/governance/TimelockController.sol";
import {ERC1967Proxy} from "@openzeppelin/contracts/proxy/ERC1967/ERC1967Proxy.sol";

import {Gateway} from "../src/Gateway.sol";
import {Portal} from "../src/Portal.sol";
import {Wire} from "../src/Wire.sol";
import {IMailbox} from "../src/interfaces/IMailbox.sol";
import {Fixture} from "./Fixture.sol";

/// @notice A later version of the portal, to upgrade to.
contract PortalV2 is Portal {
    function version() external pure returns (uint256) {
        return 2;
    }
}

contract GovernanceTest is Fixture {
    function test_TheTimelockOwnsThePortalAndTheVault() public view {
        assertEq(portal.owner(), address(timelock));
        assertEq(vault.owner(), address(timelock));
        assertEq(timelock.getMinDelay(), 48 hours);
        assertTrue(timelock.hasRole(timelock.PROPOSER_ROLE(), multisig));
        assertTrue(timelock.hasRole(timelock.EXECUTOR_ROLE(), multisig));
        // Nobody administers the timelock but itself.
        assertFalse(timelock.hasRole(timelock.DEFAULT_ADMIN_ROLE(), multisig));
        assertFalse(timelock.hasRole(timelock.DEFAULT_ADMIN_ROLE(), address(this)));
    }

    function test_AnUpgradeWaitsFortyEightHours() public {
        address next = address(new PortalV2());
        bytes memory upgrade = abi.encodeCall(portal.upgradeToAndCall, (next, ""));

        // Not the multisig directly, nor the guardian.
        for (uint256 i = 0; i < 3; ++i) {
            address caller = [multisig, guardian, alice][i];
            vm.prank(caller);
            vm.expectRevert(
                abi.encodeWithSelector(
                    OwnableUpgradeable.OwnableUnauthorizedAccount.selector, caller
                )
            );
            portal.upgradeToAndCall(next, "");
        }

        vm.startPrank(multisig);
        // Not with a shorter delay.
        vm.expectRevert(
            abi.encodeWithSelector(
                TimelockController.TimelockInsufficientDelay.selector, 47 hours, 48 hours
            )
        );
        timelock.schedule(address(portal), 0, upgrade, bytes32(0), bytes32(0), 47 hours);

        timelock.schedule(address(portal), 0, upgrade, bytes32(0), bytes32(0), 48 hours);
        // Not before the delay has passed.
        skip(48 hours - 1);
        vm.expectRevert();
        timelock.execute(address(portal), 0, upgrade, bytes32(0), bytes32(0));
        skip(1);
        timelock.execute(address(portal), 0, upgrade, bytes32(0), bytes32(0));
        vm.stopPrank();

        assertEq(PortalV2(payable(address(portal))).version(), 2);
    }

    function test_AnUpgradeKeepsTheState() public {
        deposit(alice, 250 * USDC, toTao(alice));
        credit(Wire.ASSET_TAO, 0, alice, 5 * UNIT, 0);
        address taoBefore = address(portal.tao());

        timelocked(
            address(portal), abi.encodeCall(portal.upgradeToAndCall, (address(new PortalV2()), ""))
        );

        assertEq(address(portal.tao()), taoBefore);
        assertEq(address(portal.vault()), address(vault));
        assertEq(portal.nextOrder(), 1);
        assertTrue(portal.processed(0));
        assertEq(portal.gateway(), GATEWAY);
        // The tokens and the vault still know the portal by its address.
        credit(Wire.ASSET_TAO, 0, alice, 5 * UNIT, 0);
        assertEq(tao.balanceOf(alice), 10 * UNIT);
    }

    function test_ThePendingUpgradeCanBeCancelled() public {
        bytes memory upgrade =
            abi.encodeCall(portal.upgradeToAndCall, (address(new PortalV2()), ""));
        vm.startPrank(multisig);
        timelock.schedule(address(portal), 0, upgrade, bytes32(0), bytes32(0), 48 hours);
        timelock.cancel(timelock.hashOperation(address(portal), 0, upgrade, bytes32(0), bytes32(0)));
        skip(48 hours);
        vm.expectRevert();
        timelock.execute(address(portal), 0, upgrade, bytes32(0), bytes32(0));
        vm.stopPrank();
    }

    function test_TheGuardianOnlyPauses() public {
        vm.startPrank(guardian);
        portal.pause();
        vault.pause();
        bytes memory unauthorized = abi.encodeWithSelector(
            OwnableUpgradeable.OwnableUnauthorizedAccount.selector, guardian
        );
        vm.expectRevert(unauthorized);
        portal.unpause();
        vm.expectRevert(unauthorized);
        portal.setGateway(bytes32(uint256(1)));
        vm.expectRevert(unauthorized);
        portal.setInterchainSecurityModule(guardian);
        vm.expectRevert(unauthorized);
        portal.setGuardian(guardian);
        vm.expectRevert(unauthorized);
        portal.transferOwnership(guardian);
        vm.stopPrank();
    }

    function test_OnlyTheOwnerConfiguresThePortal() public {
        timelocked(address(portal), abi.encodeCall(portal.setGateway, (bytes32(uint256(0x99)))));
        assertEq(portal.gateway(), bytes32(uint256(0x99)));
        timelocked(
            address(portal), abi.encodeCall(portal.setInterchainSecurityModule, (address(0x15)))
        );
        assertEq(portal.interchainSecurityModule(), address(0x15));
        timelocked(address(portal), abi.encodeCall(portal.setHook, (address(0x16))));
        assertEq(portal.hook(), address(0x16));
        timelocked(address(portal), abi.encodeCall(portal.setGuardian, (bob)));
        vm.prank(guardian);
        vm.expectRevert(Portal.OnlyGuardianOrOwner.selector);
        portal.pause();
        vm.prank(bob);
        portal.pause();
    }

    function test_NobodyButTheOwnerConfiguresThePortal() public {
        Portal.Ceiling memory ceiling = initialCeiling();
        for (uint256 i = 0; i < 3; ++i) {
            address caller = [stranger, guardian, multisig][i];
            bytes memory unauthorized = abi.encodeWithSelector(
                OwnableUpgradeable.OwnableUnauthorizedAccount.selector, caller
            );
            vm.startPrank(caller);
            vm.expectRevert(unauthorized);
            portal.setGateway(bytes32(uint256(0x99)));
            vm.expectRevert(unauthorized);
            portal.setInterchainSecurityModule(caller);
            vm.expectRevert(unauthorized);
            portal.setHook(caller);
            vm.expectRevert(unauthorized);
            portal.setGuardian(caller);
            vm.expectRevert(unauthorized);
            portal.setCeiling(ceiling);
            vm.expectRevert(unauthorized);
            portal.withdrawTransportFunds(payable(caller), 0);
            vm.expectRevert(unauthorized);
            portal.unpause();
            vm.stopPrank();
        }
    }

    function test_TheSecurityModuleAndTheHookAreSetFromTheStart() public {
        Portal born = Portal(
            payable(address(
                    new ERC1967Proxy(
                        address(new Portal()),
                        abi.encodeCall(
                            Portal.initialize,
                            (
                                address(timelock),
                                guardian,
                                IMailbox(address(mailbox)),
                                address(0x15),
                                address(0x16),
                                HUB_DOMAIN,
                                GATEWAY,
                                vault,
                                initialCeiling(),
                                initialLabel()
                            )
                        )
                    )
                ))
        );
        assertEq(born.interchainSecurityModule(), address(0x15));
        assertEq(born.hook(), address(0x16));
    }

    function test_ThePortalIsInitializedOnceAndItsLogicNever() public {
        vm.expectRevert(Initializable.InvalidInitialization.selector);
        portal.initialize(
            alice,
            alice,
            IMailbox(address(mailbox)),
            address(0),
            address(0),
            1,
            bytes32(0),
            vault,
            initialCeiling(),
            initialLabel()
        );

        Portal logic = new Portal();
        vm.expectRevert(Initializable.InvalidInitialization.selector);
        logic.initialize(
            alice,
            alice,
            IMailbox(address(mailbox)),
            address(0),
            address(0),
            1,
            bytes32(0),
            vault,
            initialCeiling(),
            initialLabel()
        );
    }

    /// A network refuses a contract whose code is larger than 24,576 bytes (EIP-170). The
    /// network of these tests does not, so the tests would pass with a portal that
    /// cannot be deployed.
    function test_TheCodeOfThePortalAndTheGatewayFitsTheSizeLimit() public {
        assertLe(address(new Portal()).code.length, 24_576);
        assertLe(address(new Gateway()).code.length, 24_576);
        assertLe(address(vault).code.length, 24_576);
        assertLe(address(tao).code.length, 24_576);
    }

    function test_OwnershipMovesInTwoSteps() public {
        timelocked(address(portal), abi.encodeCall(portal.transferOwnership, (bob)));
        // Still the timelock, until the new owner accepts.
        assertEq(portal.owner(), address(timelock));
        vm.prank(bob);
        portal.acceptOwnership();
        assertEq(portal.owner(), bob);
    }
}
