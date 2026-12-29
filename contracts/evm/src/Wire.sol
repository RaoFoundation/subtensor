// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

/// @title The messages between a portal and the hub of the canonical rails.
/// @notice Both directions are plain ABI encodings. The hub's side of this format is
/// `pallets/rails/src/wire.rs` in the subtensor repository; the two must agree, and
/// `test/Wire.t.sol` holds the same test vectors as that file.
///
/// All amounts have 9 decimals, whatever a token has on its chain.
library Wire {
    /// @notice The version of the order encoding.
    uint8 internal constant ORDER_VERSION = 1;

    /// @notice What an order pays with, and what a credit pays.
    uint8 internal constant ASSET_STABLE = 0;
    uint8 internal constant ASSET_TAO = 1;
    uint8 internal constant ASSET_ALPHA = 2;
    /// @notice The token of a validator basket. The netuid field carries the basket's id.
    uint8 internal constant ASSET_BASKET = 3;

    /// @notice What an order asks for.
    uint8 internal constant TO_STABLE = 0;
    uint8 internal constant TO_TAO = 1;
    uint8 internal constant TO_ALPHA = 2;
    uint8 internal constant TO_CREDITS = 3;
    uint8 internal constant TO_NATIVE_TUSD = 4;
    uint8 internal constant TO_NATIVE_TAO = 5;
    /// @notice The product "Basket": the token of a validator basket, minted on this
    /// chain. An order with this destination is the message that buys a basket. The
    /// netuid field carries the basket's id.
    uint8 internal constant TO_BASKET = 6;
    /// @notice The interest that the vault's savings earned, which the portal sends as its
    /// own order: the hub mints it as tUSD into the protocol's liquidity in its pool. Only
    /// the portal sends it (`Portal.reportInterest`); `check` refuses it.
    uint8 internal constant TO_INTEREST = 7;

    /// @notice The kinds of message the hub sends.
    uint8 internal constant KIND_CREDIT = 1;
    uint8 internal constant KIND_REGISTER_TOKEN = 2;
    uint8 internal constant KIND_ORDER_LIMIT = 3;
    uint8 internal constant KIND_LIMITS = 4;
    uint8 internal constant KIND_NETUID_LIMIT = 5;
    /// @notice Reserved for wrapped gamma (lock-and-mint). The hub sends no such message,
    /// and a portal refuses one.
    uint8 internal constant KIND_MINT_GAMMA = 6;
    /// @notice Creates the token of a validator basket. Laid out as `KIND_REGISTER_TOKEN`,
    /// with the basket's id in the place of the netuid.
    uint8 internal constant KIND_REGISTER_BASKET = 7;
    /// @notice The hub's bridge validators from now, and how many must sign. The set
    /// before the change signs this message.
    uint8 internal constant KIND_VALIDATOR_SET = 8;
    /// @notice Starts the portal: until this message it takes no order.
    uint8 internal constant KIND_START = 9;
    /// @notice The subnet of an alpha token published a new name: the token takes it.
    uint8 internal constant KIND_RENAME_TOKEN = 10;
    /// @notice What stands behind the shares of canonical tokens, all chains together: for
    /// each token, the stake and the number of shares. One message carries the totals of
    /// many tokens. A token keeps the newest and derives what one share is worth from them,
    /// so that no holder's balance needs a write when the stake earns.
    uint8 internal constant KIND_TOTALS = 11;
    /// @notice The validators of a basket and their weights, in force from now. The portal
    /// tells explorers in an event; nothing else changes.
    uint8 internal constant KIND_BASKET = 12;

    /// @notice What a payer wants for what it pays.
    /// @param kind One of the `TO_` constants.
    /// @param netuid The subnet of an alpha token or of credits, the id of a basket. For
    /// `TO_STABLE` the stablecoin to pay in: its place in the vault's list plus one, or 0
    /// for the one that the recipient chose at the vault. Else 0.
    /// @param recipient `TO_STABLE`, `TO_TAO`, `TO_ALPHA`, `TO_BASKET`: an address on this
    /// chain, left-padded. `TO_CREDITS`: the service's account on Bittensor.
    /// `TO_NATIVE_*`: an account on Bittensor.
    /// @param beneficiary `TO_CREDITS`: the address the credits are for, else 0.
    struct Destination {
        uint8 kind;
        uint16 netuid;
        bytes32 recipient;
        address beneficiary;
    }

    /// @notice An order: the portal has locked or burned `amount` of `source` for `payer`.
    /// For a deposit (`ASSET_STABLE`) `sourceNetuid` is the stablecoin that the payer
    /// paid, numbered as a `TO_STABLE` destination numbers it: a refund goes back in it.
    struct Order {
        uint8 version;
        uint64 nonce;
        address payer;
        uint8 source;
        uint16 sourceNetuid;
        uint64 amount;
        uint8 destination;
        uint16 destinationNetuid;
        bytes32 recipient;
        address beneficiary;
        uint64 minOut;
        uint64 deadline;
    }

    /// @notice The hub tells the portal to pay `amount` of an asset to `to`.
    /// @param nonce The hub's sequence number of the message for this portal.
    /// @param answersOrder Whether the credit answers the order `order` of this portal.
    /// @param refund Whether it returns what that order took, not what it bought.
    /// @param netuid The subnet of an alpha token, the id of a basket. For the stablecoin
    /// the coin to pay in, numbered as a `TO_STABLE` destination numbers it.
    /// @param rate For a token whose unit is a share of stake (TAO, an alpha token, a
    /// basket token): the stake one unit is worth now, times 1e18. Else 0.
    /// @param orderLimit The order limit of the portal when the hub wrote the message:
    /// the portal may send the orders whose nonce is below it. The hub has set aside what
    /// it needs to answer them. A total, not a number of new orders.
    struct Credit {
        uint64 nonce;
        uint8 asset;
        uint16 netuid;
        address to;
        uint64 amount;
        bool answersOrder;
        uint64 order;
        bool refund;
        uint128 rate;
        uint64 orderLimit;
    }

    /// @notice The hub tells the portal to create the alpha token of `netuid`, or with
    /// `KIND_REGISTER_BASKET` the token of the validator basket whose id `netuid` is.
    /// @param token The address the hub's registry lists for it.
    struct RegisterToken {
        uint64 nonce;
        uint16 netuid;
        address token;
        string name;
        string symbol;
    }

    /// @notice The limits on what the portals of this chain carry, in dollars with 9
    /// decimals. A rate is what a window of one hour admits: what a deposit uses of it is
    /// given back evenly over the hour.
    /// @param escrowCap The most of the stablecoin that the chain's portals hold for the hub.
    /// @param perMessage The most that one message carries.
    /// @param chainHourly The hourly rate of the chain, for each direction.
    /// @param netuidHourly The hourly rate of each subnet, for each direction, unless the
    /// subnet has a rate of its own.
    /// @param minDeposit The least of the stablecoin that one deposit locks.
    /// @param basketHourly The hourly rate of each validator basket, for each direction.
    struct Limits {
        uint64 escrowCap;
        uint64 perMessage;
        uint64 chainHourly;
        uint64 netuidHourly;
        uint64 minDeposit;
        uint64 basketHourly;
    }

    /// @notice The hub tells the portal the limits of its chain.
    /// @param nonce The hub's sequence number of the message for this portal.
    /// @param version How often the hub's admin has changed the limits of the chain. It
    /// only rises, and the portal keeps the limits of the highest version.
    struct LimitsUpdate {
        uint64 nonce;
        uint64 version;
        Limits limits;
    }

    /// @notice The hub tells the portal the hourly rate of one subnet.
    /// @param own Whether the subnet has a rate of its own. If not, it has the rate that
    /// the chain's limits give every subnet, and `hourly` is zero.
    struct NetuidLimitUpdate {
        uint64 nonce;
        uint64 version;
        uint16 netuid;
        bool own;
        uint64 hourly;
    }

    /// @notice The hub tells the portal what stands behind the shares of a token, all
    /// chains together. `asset` and `netuid` name the token as in a credit.
    /// @param stake The stake behind all shares, with 9 decimals.
    /// @param shares All shares, on every chain, with 9 decimals.
    /// @notice A validator of a basket: its hotkey on Bittensor and its weight, in
    /// millionths of the basket.
    struct Constituent {
        bytes32 hotkey;
        uint32 weight;
    }

    struct Totals {
        uint8 asset;
        uint16 netuid;
        uint64 stake;
        uint64 shares;
    }

    /// @dev The bytes of one packed token of a totals message, and of one packed validator
    /// of a basket's composition.
    uint256 internal constant TOTALS_SIZE = 19;
    uint256 internal constant CONSTITUENT_SIZE = 36;

    error NotAnAddress(bytes32 recipient);
    error NoRecipient();
    error UnknownDestination(uint8 kind);
    error UnusedField();
    error BadPacking();

    /// @notice Reverts unless `destination` is one the hub can decode and the spoke can pay:
    /// the hub accepts an order in exactly one encoding, with every unused field zero, and
    /// nothing can be paid to the zero address. An order to the zero address would settle on
    /// the hub and then never pay out: a token cannot be minted to it.
    /// @notice Whether a destination of `kind` pays an address of the portal's chain.
    function isAddress(uint8 kind_) internal pure returns (bool) {
        return kind_ <= TO_ALPHA || kind_ == TO_BASKET;
    }

    function check(Destination calldata destination) internal pure {
        bool isAddress_ = isAddress(destination.kind);
        if (destination.kind > TO_BASKET) revert UnknownDestination(destination.kind);
        if (destination.recipient == bytes32(0)) revert NoRecipient();
        if (isAddress_ && uint256(destination.recipient) >> 160 != 0) {
            revert NotAnAddress(destination.recipient);
        }
        bool hasNetuid = destination.kind == TO_STABLE || destination.kind == TO_ALPHA
            || destination.kind == TO_CREDITS || destination.kind == TO_BASKET;
        if (!hasNetuid && destination.netuid != 0) revert UnusedField();
        if (destination.kind == TO_CREDITS) {
            if (destination.beneficiary == address(0)) revert NoRecipient();
        } else if (destination.beneficiary != address(0)) {
            revert UnusedField();
        }
    }

    function encode(Order memory order) internal pure returns (bytes memory) {
        return abi.encode(order);
    }

    function decodeOrder(bytes calldata body) internal pure returns (Order memory) {
        return abi.decode(body, (Order));
    }

    /// @notice The kind of a message of the hub: its first word.
    function kind(bytes calldata body) internal pure returns (uint8) {
        return abi.decode(body, (uint8));
    }

    /// @dev A struct of static fields is encoded as its fields in a row, so the kind and
    /// the struct decode what the hub wrote as eleven words.
    function decodeCredit(bytes calldata body) internal pure returns (Credit memory credit) {
        (, credit) = abi.decode(body, (uint8, Credit));
    }

    function decodeRegisterToken(bytes calldata body)
        internal
        pure
        returns (RegisterToken memory register)
    {
        (, register.nonce, register.netuid, register.token, register.name, register.symbol) =
            abi.decode(body, (uint8, uint64, uint16, address, string, string));
    }

    /// @notice A message that only brings the order limit: the hub's sequence number of
    /// the message, and the limit. See `Credit.orderLimit`.
    function decodeOrderLimit(bytes calldata body)
        internal
        pure
        returns (uint64 nonce, uint64 orderLimit)
    {
        (, nonce, orderLimit) = abi.decode(body, (uint8, uint64, uint64));
    }

    /// @dev Structs of static fields: the kind and the update decode what the hub wrote
    /// as nine words.
    function decodeLimits(bytes calldata body) internal pure returns (LimitsUpdate memory update) {
        (, update) = abi.decode(body, (uint8, LimitsUpdate));
    }

    /// @notice A new set of the hub's bridge validators: the hub's sequence number of the
    /// message, the set's epoch, how many must sign, and the validators in their order.
    function decodeValidatorSet(bytes calldata body)
        internal
        pure
        returns (uint64 nonce, uint32 epoch, uint32 threshold, address[] memory validators)
    {
        (, nonce, epoch, threshold, validators) =
            abi.decode(body, (uint8, uint64, uint32, uint32, address[]));
    }

    /// @notice A new name for the alpha token of `netuid`: the hub's sequence number of
    /// the message, the netuid and the name. The symbol never changes.
    function decodeRenameToken(bytes calldata body)
        internal
        pure
        returns (uint64 nonce, uint16 netuid, string memory name)
    {
        (, nonce, netuid, name) = abi.decode(body, (uint8, uint64, uint16, string));
    }

    /// @notice The start of the portal: the hub's sequence number of the message.
    function decodeStart(bytes calldata body) internal pure returns (uint64 nonce) {
        (, nonce) = abi.decode(body, (uint8, uint64));
    }

    /// @dev The kind and the hub's sequence number in two words, then the totals of one
    /// token or more, each packed in 19 bytes: the asset (1), the netuid or the basket
    /// (2), the stake (8) and the shares (8), big-endian.
    function decodeTotals(bytes calldata body)
        internal
        pure
        returns (uint64 nonce, Totals[] memory totals)
    {
        (, nonce) = abi.decode(body, (uint8, uint64));
        bytes calldata packed = body[64:];
        if (packed.length % TOTALS_SIZE != 0) revert BadPacking();
        totals = new Totals[](packed.length / TOTALS_SIZE);
        for (uint256 i = 0; i < totals.length; ++i) {
            bytes calldata entry = packed[i * TOTALS_SIZE:(i + 1) * TOTALS_SIZE];
            totals[i] = Totals(
                uint8(entry[0]),
                uint16(bytes2(entry[1:3])),
                uint64(bytes8(entry[3:11])),
                uint64(bytes8(entry[11:19]))
            );
        }
    }

    /// @dev The kind, the hub's sequence number and the basket in three words, then each
    /// validator packed in 36 bytes: its hotkey (32) and its weight in millionths (4).
    function decodeBasket(bytes calldata body)
        internal
        pure
        returns (uint64 nonce, uint16 basket, Constituent[] memory validators)
    {
        (, nonce, basket) = abi.decode(body, (uint8, uint64, uint16));
        bytes calldata packed = body[96:];
        if (packed.length % CONSTITUENT_SIZE != 0) revert BadPacking();
        validators = new Constituent[](packed.length / CONSTITUENT_SIZE);
        for (uint256 i = 0; i < validators.length; ++i) {
            bytes calldata entry = packed[i * CONSTITUENT_SIZE:(i + 1) * CONSTITUENT_SIZE];
            validators[i] = Constituent(bytes32(entry[0:32]), uint32(bytes4(entry[32:36])));
        }
    }

    /// @dev The hub's encoding of a totals message, for tests and tools.
    function encodeTotals(uint64 nonce, Totals[] memory totals)
        internal
        pure
        returns (bytes memory body)
    {
        body = abi.encode(KIND_TOTALS, nonce);
        for (uint256 i = 0; i < totals.length; ++i) {
            body = abi.encodePacked(
                body, totals[i].asset, totals[i].netuid, totals[i].stake, totals[i].shares
            );
        }
    }

    /// @dev The hub's encoding of a basket's composition, for tests and tools.
    function encodeBasket(uint64 nonce, uint16 basket, Constituent[] memory validators)
        internal
        pure
        returns (bytes memory body)
    {
        body = abi.encode(KIND_BASKET, nonce, basket);
        for (uint256 i = 0; i < validators.length; ++i) {
            body = abi.encodePacked(body, validators[i].hotkey, validators[i].weight);
        }
    }

    function decodeNetuidLimit(bytes calldata body)
        internal
        pure
        returns (NetuidLimitUpdate memory update)
    {
        (, update) = abi.decode(body, (uint8, NetuidLimitUpdate));
    }
}
