// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {IERC1271} from "@openzeppelin/contracts/interfaces/IERC1271.sol";

import {Wire} from "../src/Wire.sol";
import {MockMulticall3} from "../src/mocks/MockMulticall3.sol";
import {MockWallet, MockWalletFactory} from "../src/mocks/MockWallet.sol";
import {Fixture} from "./Fixture.sol";

/// @notice A payer of the rails need not have a key. These tests use the contract wallet
/// of the local rig: the path of a real one is the same.
contract WalletsTest is Fixture {
    bytes4 internal constant MAGIC = IERC1271.isValidSignature.selector;
    bytes32 internal constant SERVICE = keccak256("service");

    MockWalletFactory internal factory = new MockWalletFactory();
    MockMulticall3 internal multicall = new MockMulticall3();
    address internal carol;
    uint256 internal carolKey;

    function setUp() public override {
        super.setUp();
        (carol, carolKey) = makeAddrAndKey("carol");
    }

    function signedBy(uint256 key, bytes32 digest) internal pure returns (bytes memory) {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, digest);
        return abi.encodePacked(r, s, v);
    }

    /// A contract wallet deposits for credits, the order names the wallet as the payer
    /// and as the address that the credit is for, and a refund returns to the wallet.
    function test_AContractWalletDepositsAndIsRefunded() public {
        MockWallet wallet = factory.deploy(carol);
        stable.mint(address(wallet), 300 * USDC);
        Wire.Destination memory credits = toCredits(51, SERVICE, address(wallet));

        // Another caller than the transaction's sender: the vault and the portal ask for
        // no key.
        vm.startPrank(carol, carol);
        wallet.execute(
            address(stable), abi.encodeCall(stable.approve, (address(vault), 300 * USDC))
        );
        bytes memory result = wallet.execute(
            address(vault),
            abi.encodeCall(
                vault.deposit,
                (address(stable), 300 * USDC, credits, uint64(290 * UNIT), 1_900_000_000)
            )
        );
        vm.stopPrank();

        uint64 nonce = abi.decode(result, (uint64));
        Wire.Order memory order = lastOrder();
        assertEq(order.payer, address(wallet));
        assertEq(order.beneficiary, address(wallet));
        assertEq(order.destination, Wire.TO_CREDITS);
        assertEq(stable.balanceOf(address(wallet)), 0);
        assertEq(portal.escrowed(), 300 * UNIT);

        // The hub could not settle it: the stablecoin returns to the wallet.
        refundOrder(nonce, address(wallet), uint64(300 * UNIT));
        assertEq(stable.balanceOf(address(wallet)), 300 * USDC);
        assertEq(portal.escrowed(), 0);
    }

    function test_AContractWalletSellsATokenAndIsPaid() public {
        MockWallet wallet = factory.deploy(carol);
        deposit(alice, 1_000 * USDC, toTao(address(wallet)));
        credit(Wire.ASSET_TAO, 0, address(wallet), 2 * UNIT, 0);

        vm.prank(carol);
        wallet.execute(
            address(tao),
            abi.encodeCall(
                tao.sell, (uint64(2 * UNIT), toStable(address(wallet)), 0, type(uint64).max)
            )
        );
        assertEq(lastOrder().payer, address(wallet));
        assertEq(tao.balanceOf(address(wallet)), 0);

        credit(Wire.ASSET_STABLE, 0, address(wallet), 800 * UNIT, 0);
        assertEq(stable.balanceOf(address(wallet)), 800 * USDC);
    }

    function test_OnlyTheOwnerActsThroughTheWallet() public {
        MockWallet wallet = factory.deploy(carol);
        stable.mint(address(wallet), 100 * USDC);
        vm.prank(stranger);
        vm.expectRevert(MockWallet.OnlyOwner.selector);
        wallet.execute(address(stable), abi.encodeCall(stable.transfer, (stranger, 100 * USDC)));
        assertEq(stable.balanceOf(address(wallet)), 100 * USDC);
    }

    // ---------------------------------------------------------------- who signs for a wallet

    /// What a service asks a wallet on the payer's chain (ERC-1271).
    function test_TheWalletTakesItsOwnersSignatureAndNoOther() public {
        MockWallet wallet = factory.deploy(carol);
        bytes32 digest = keccak256("a request");
        assertEq(wallet.isValidSignature(digest, signedBy(carolKey, digest)), MAGIC);

        (, uint256 otherKey) = makeAddrAndKey("mallory");
        assertEq(wallet.isValidSignature(digest, signedBy(otherKey, digest)), bytes4(0xffffffff));
        // Not for another request, and not a signature that is no signature.
        assertEq(
            wallet.isValidSignature(keccak256("another"), signedBy(carolKey, digest)),
            bytes4(0xffffffff)
        );
        assertEq(wallet.isValidSignature(digest, hex"00"), bytes4(0xffffffff));
    }

    /// A wallet that is not deployed yet (EIP-6492): one read-only call has the factory
    /// deploy it and asks it. This is the call that the reference verifier makes.
    function test_AWalletThatIsNotDeployedIsDeployedAndAskedInOneCall() public {
        address wallet = factory.walletOf(carol);
        assertEq(wallet.code.length, 0);
        bytes32 digest = keccak256("a request");
        bytes memory signature = signedBy(carolKey, digest);

        MockMulticall3.Call3[] memory calls = new MockMulticall3.Call3[](2);
        calls[0] =
            MockMulticall3.Call3(address(factory), true, abi.encodeCall(factory.deploy, (carol)));
        calls[1] = MockMulticall3.Call3(
            wallet, true, abi.encodeCall(IERC1271.isValidSignature, (digest, signature))
        );

        uint256 snapshot = vm.snapshotState();
        MockMulticall3.Result[] memory results = multicall.aggregate3(calls);
        assertTrue(results[0].success);
        assertTrue(results[1].success);
        assertEq(bytes4(results[1].returnData), MAGIC);
        // A service makes this call read-only: the chain keeps nothing of it.
        vm.revertToState(snapshot);
        assertEq(wallet.code.length, 0);

        // Without the deployment the address has no code, and gives no answer.
        calls[0].callData = hex"";
        calls[0].target = address(0xdead);
        results = multicall.aggregate3(calls);
        assertEq(results[1].returnData.length, 0);

        // A wallet that is deployed already answers, though its factory refuses.
        factory.deploy(carol);
        calls[0] =
            MockMulticall3.Call3(address(factory), true, abi.encodeCall(factory.deploy, (carol)));
        results = multicall.aggregate3(calls);
        assertFalse(results[0].success);
        assertEq(bytes4(results[1].returnData), MAGIC);
        // A call that may not fail reverts the whole.
        calls[0].allowFailure = false;
        vm.expectRevert(abi.encodeWithSelector(MockMulticall3.CallFailed.selector, 0));
        multicall.aggregate3(calls);
    }

    function test_TheFactoryDeploysWhereItSays() public {
        address expected = factory.walletOf(carol);
        MockWallet wallet = factory.deploy(carol);
        assertEq(address(wallet), expected);
        assertEq(wallet.owner(), carol);
        assertTrue(factory.walletOf(alice) != expected);
    }
}
