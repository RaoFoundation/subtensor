// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {ERC1967Proxy} from "@openzeppelin/contracts/proxy/ERC1967/ERC1967Proxy.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {SafeCast} from "@openzeppelin/contracts/utils/math/SafeCast.sol";
import {Script} from "forge-std/Script.sol";

import {Portal} from "../src/Portal.sol";
import {RailsIsm} from "../src/RailsIsm.sol";
import {Vault} from "../src/Vault.sol";
import {IAmlOracle} from "../src/interfaces/IAmlOracle.sol";
import {IMailbox} from "../src/interfaces/IMailbox.sol";
import {IPortal} from "../src/interfaces/IPortal.sol";
import {IPsm3} from "../src/interfaces/IPsm3.sol";
import {MockPsm3} from "../src/mocks/MockPsm3.sol";
import {MockSanctions} from "../src/mocks/MockSanctions.sol";
import {MockSavings} from "../src/mocks/MockSavings.sol";
import {MockStable} from "../src/mocks/MockStable.sol";
import {MockUsds} from "../src/mocks/MockUsds.sol";
import {IWardMintable, UsdsFaucet} from "../src/mocks/UsdsFaucet.sol";
import {AlphaToken} from "../src/tokens/AlphaToken.sol";

interface IWards {
    function rely(address usr) external;
}

/// OpenZeppelin's `TimelockController`, as far as the deployment checks it.
interface ITimelock {
    function getMinDelay() external view returns (uint256);
    function hasRole(bytes32 role, address account) external view returns (bool);
}

/// @notice Deploys a spoke: the vault, the security module of the hub's bridge validators
/// and the portal. On a test network it also deploys what the spoke needs and the network
/// lacks: USDC, USDS, sUSDS with its PSM, and two AML lists.
///
/// Environment:
/// - `MAILBOX`: the Hyperlane Mailbox on this chain.
/// - `HUB_DOMAIN`: the Hyperlane domain of Bittensor (the hub's `HubDomain`).
/// - `HUB`: the hub's sender in its messages, 32 bytes (the `RailsApi.hub_identity`
///   runtime API).
/// - `HOOK`: the hub's merkle tree, 32 bytes, the third value of `RailsApi.hub_identity`.
///   It names the hub's genesis: the security module takes no checkpoint of another
///   network.
/// - `VALIDATORS`, `THRESHOLD`, `EPOCH`: the hub's bridge validators now, comma separated
///   in their order, how many must sign, and their epoch.
/// - `OWNER`: owns the portal and the vault: a timelock on a public network. On Base and
///   Ethereum the script refuses an owner that is not a `TimelockController` with a delay
///   of at least `MIN_OWNER_DELAY`, that does not administer itself, or that the deployer
///   or the guardian administers. It cannot prove that the contract is a genuine
///   `TimelockController`: verify its code and its roles before the deployment.
/// - `GUARDIAN`: may pause. On Base and Ethereum it must not be the owner.
/// - `USDC`, `USDS`, `SUSDS`, `PSM`: the stablecoins, sUSDS and Spark's PSM3. On a test
///   network leave `PSM` unset: mocks are deployed for what is unset. A USDS that is set
///   must let the deployer `rely` the mock PSM, which mints it.
/// - `AML_ORACLES`: comma separated. On a test network leave unset: two mock lists.
/// - `RELEASE_LIMIT`, `RELEASE_PERIOD`: the vault's allowance, in whole dollars and in
///   seconds.
/// - `CEILING_ESCROW`, `CEILING_MESSAGE`, `CEILING_CHAIN_HOURLY`, `CEILING_NETUID_HOURLY`,
///   `CEILING_BASKET_HOURLY`: the portal's hard ceiling, in whole dollars.
/// - `NAME_PREFIX`, `SYMBOL_PREFIX`: the deployment's label (see `Portal.Label`).
/// - `PUBLIC_NETWORK`: `true` holds a network other than Base and Ethereum to the rules of a
///   public one: no mocks, every stablecoin and the PSM set.
/// - `USDS_FAUCET`: on a test network, `true` deploys a faucet of 1,000 USDS an hour per
///   address and makes it a ward of USDS. The deployer must be a ward.
/// - `OUTPUT`: where to write the addresses, under `deployments/`. It also holds
///   `alphaTokenCode`, the hash that the hub's `set_alpha_token_code` takes, and
///   `basketTokenCode`, the address (`Portal.basketCode`) that `set_basket_token_code`
///   takes.
/// - `PRIVATE_KEY`: the deployer's key, optional: else Foundry's own signer options.
contract DeploySpoke is Script {
    struct Assets {
        address usdc;
        address usds;
        address susds;
        address psm;
    }

    /// @notice The least delay of the owner's timelock on a public network.
    uint256 public constant MIN_OWNER_DELAY = 2 days;

    bool private _mainnet;

    function run() external {
        // Base, Ethereum, and any network that the operator calls public.
        _mainnet = block.chainid == 8453 || block.chainid == 1 || vm.envOr("PUBLIC_NETWORK", false);
        // `PRIVATE_KEY` signs, if it is set: a key never needs to be on a command line.
        uint256 key = vm.envOr("PRIVATE_KEY", uint256(0));
        if (key == 0) vm.startBroadcast();
        else vm.startBroadcast(key);
        (, address deployer,) = vm.readCallers();
        if (_mainnet) _checkOwner(deployer);
        Assets memory assets = _assets();
        IAmlOracle[] memory oracles = _oracles();

        Portal implementation = new Portal();
        // The vault and the security module are built for the portal's address: the proxy
        // after them.
        address proxy = vm.computeCreateAddress(deployer, vm.getNonce(deployer) + 2);
        Vault vault = _vault(assets, proxy);
        RailsIsm ism = new RailsIsm(
            proxy,
            vm.envBytes32("HOOK"),
            uint32(vm.envUint("EPOCH")),
            uint32(vm.envUint("THRESHOLD")),
            vm.envAddress("VALIDATORS", ",")
        );
        Portal portal = _portal(implementation, vault, ism, oracles);
        require(address(portal) == proxy, "the portal is not where the vault expects it");
        address faucet = _faucet(assets.usds);
        vm.stopBroadcast();

        string memory json = "spoke";
        if (faucet != address(0)) vm.serializeAddress(json, "usdsFaucet", faucet);
        vm.serializeBytes32(json, "alphaTokenCode", keccak256(type(AlphaToken).creationCode));
        // Not a hash: the hub's `set_basket_token_code` takes the address of the code that
        // the portal clones for each basket.
        vm.serializeAddress(json, "basketTokenCode", address(portal.basketCode()));
        vm.serializeAddress(json, "usdc", assets.usdc);
        vm.serializeAddress(json, "usds", assets.usds);
        vm.serializeAddress(json, "susds", assets.susds);
        vm.serializeAddress(json, "psm", assets.psm);
        vm.serializeAddress(json, "amlOracles", _addresses(oracles));
        vm.serializeAddress(json, "vault", address(vault));
        vm.serializeAddress(json, "ism", address(ism));
        vm.serializeAddress(json, "portalImplementation", address(implementation));
        vm.serializeAddress(json, "mailbox", vm.envAddress("MAILBOX"));
        vm.serializeUint(json, "chainId", block.chainid);
        vm.serializeAddress(json, "tao", address(portal.tao()));
        string memory output = vm.serializeAddress(json, "portal", address(portal));
        vm.writeJson(output, string.concat("deployments/", vm.envString("OUTPUT")));
    }

    function _portal(Portal implementation, Vault vault, RailsIsm ism, IAmlOracle[] memory oracles)
        private
        returns (Portal)
    {
        bytes memory initialize = abi.encodeCall(
            Portal.initialize,
            (
                vm.envAddress("OWNER"),
                vm.envAddress("GUARDIAN"),
                IMailbox(vm.envAddress("MAILBOX")),
                address(ism),
                uint32(vm.envUint("HUB_DOMAIN")),
                vm.envBytes32("HUB"),
                vault,
                _ceiling(),
                _label(),
                oracles
            )
        );
        return Portal(payable(address(new ERC1967Proxy(address(implementation), initialize))));
    }

    /// @dev On a public network the owner upgrades the portal and moves the vault's
    /// limits: it must be a timelock, and the guardian someone else. A `TimelockController`
    /// administers itself; an admin beside it could grant itself the roles and skip the
    /// delay, so neither the deployer nor the guardian may be one. A contract that only
    /// answers a delay, or that answers every question the same, is refused.
    function _checkOwner(address deployer) private view {
        address owner = vm.envAddress("OWNER");
        address guardian = vm.envAddress("GUARDIAN");
        require(owner.code.length != 0, "the owner is not a contract: use a timelock");
        (bool ok, bytes memory delay) = owner.staticcall(abi.encodeCall(ITimelock.getMinDelay, ()));
        require(
            ok && delay.length == 32 && abi.decode(delay, (uint256)) >= MIN_OWNER_DELAY
                && _isAdmin(owner, owner) && !_isAdmin(owner, deployer)
                && !_isAdmin(owner, guardian),
            "the owner is not a timelock with the least delay"
        );
        require(guardian != owner, "the guardian is the owner");
    }

    /// @dev Whether `timelock` answers that `account` holds its admin role. Any answer
    /// other than a plain true counts as true for a stranger, as no for the timelock.
    function _isAdmin(address timelock, address account) private view returns (bool) {
        (bool ok, bytes memory answer) =
            timelock.staticcall(abi.encodeCall(ITimelock.hasRole, (bytes32(0), account)));
        if (!ok || answer.length != 32) return account != timelock;
        uint256 word = abi.decode(answer, (uint256));
        if (word > 1) return account != timelock;
        return word == 1;
    }

    /// @dev On a test network with `USDS_FAUCET`: a faucet of USDS, made a ward of it.
    function _faucet(address usds) private returns (address) {
        if (!vm.envOr("USDS_FAUCET", false)) return address(0);
        require(!_mainnet, "no faucet on a public network");
        UsdsFaucet faucet = new UsdsFaucet(IWardMintable(usds), 1_000e18, 1 hours);
        IWards(usds).rely(address(faucet));
        return address(faucet);
    }

    function _assets() private returns (Assets memory assets) {
        assets.usdc = vm.envOr("USDC", address(0));
        assets.usds = vm.envOr("USDS", address(0));
        assets.susds = vm.envOr("SUSDS", address(0));
        assets.psm = vm.envOr("PSM", address(0));
        if (assets.psm != address(0)) {
            require(
                assets.usdc != address(0) && assets.usds != address(0)
                    && assets.susds != address(0),
                "with PSM set, set USDC, USDS and SUSDS too"
            );
            return assets;
        }
        require(!_mainnet, "set USDC, USDS, SUSDS and PSM on a public network");
        bool ownUsds = assets.usds == address(0);
        if (assets.usdc == address(0)) assets.usdc = address(new MockStable());
        if (ownUsds) assets.usds = address(new MockUsds());
        // sUSDS earns 5% a year.
        MockSavings savings = new MockSavings(5e16);
        MockPsm3 psm = new MockPsm3(assets.usdc, assets.usds, savings);
        savings.setMinter(address(psm));
        // The mock PSM mints the USDS that it pays out.
        if (!ownUsds) IWards(assets.usds).rely(address(psm));
        assets.susds = address(savings);
        assets.psm = address(psm);
    }

    function _oracles() private returns (IAmlOracle[] memory oracles) {
        address[] memory given = vm.envOr("AML_ORACLES", ",", new address[](0));
        if (given.length == 0) {
            require(!_mainnet, "set AML_ORACLES on a public network");
            // A list as Chainalysis keeps one, and the operator's own.
            given = new address[](2);
            given[0] = address(new MockSanctions());
            given[1] = address(new MockSanctions());
        }
        oracles = new IAmlOracle[](given.length);
        for (uint256 i = 0; i < given.length; i++) {
            oracles[i] = IAmlOracle(given[i]);
        }
    }

    function _vault(Assets memory assets, address proxy) private returns (Vault) {
        address[] memory accepted = new address[](2);
        accepted[0] = assets.usdc;
        accepted[1] = assets.usds;
        return new Vault(
            IERC20(assets.susds),
            IPsm3(assets.psm),
            IERC20(assets.usds),
            accepted,
            IPortal(proxy),
            vm.envAddress("OWNER"),
            vm.envAddress("GUARDIAN"),
            uint128(_dollars("RELEASE_LIMIT")),
            uint64(vm.envUint("RELEASE_PERIOD"))
        );
    }

    function _addresses(IAmlOracle[] memory oracles) private pure returns (address[] memory list) {
        list = new address[](oracles.length);
        for (uint256 i = 0; i < oracles.length; i++) {
            list[i] = address(oracles[i]);
        }
    }

    /// @dev Foundry drops the spaces at the ends of a variable, so the space between the
    /// name's prefix and a token's name is put here.
    function _label() private view returns (Portal.Label memory) {
        string memory name = vm.envOr("NAME_PREFIX", string(""));
        return Portal.Label({
            name: bytes(name).length == 0 ? name : string.concat(name, " "),
            symbol: vm.envOr("SYMBOL_PREFIX", string(""))
        });
    }

    /// @dev The ceiling is given in whole dollars; the portal counts with 9 decimals.
    function _ceiling() private view returns (Portal.Ceiling memory) {
        return Portal.Ceiling({
            escrowCap: _dollars("CEILING_ESCROW"),
            perMessage: _dollars("CEILING_MESSAGE"),
            chainHourly: _dollars("CEILING_CHAIN_HOURLY"),
            netuidHourly: _dollars("CEILING_NETUID_HOURLY"),
            basketHourly: _dollars("CEILING_BASKET_HOURLY")
        });
    }

    function _dollars(string memory name) private view returns (uint64) {
        return SafeCast.toUint64(vm.envUint(name) * 1e9);
    }
}
