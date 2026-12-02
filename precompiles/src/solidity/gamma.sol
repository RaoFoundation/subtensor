// SPDX-License-Identifier: MIT
pragma solidity ^0.8.0;

address constant IGAMMA_ADDRESS = 0x0000000000000000000000000000000000000814;

/// Gamma deposits, balances and spends, each call dispatched as the caller's mapped account.
/// TAO amounts are in rao, alpha amounts in alpha rao, and gamma amounts in gamma units
/// (10^9 per US dollar). An optional argument is a `has…` flag and its value; the value is
/// ignored when the flag is false. A deposit opens only at a hotkey no other coldkey owns. A
/// call the runtime refuses reverts with no return data.
interface IGamma {
    /// Buys alpha on `netuid` with `amount` rao of the caller's TAO, burns it, and credits its
    /// gamma to the caller's deposit at `hotkey`, which must have `dailySpendCap` when it is
    /// given, or opens with it, or with no cap when it is not. Fails below `minAmountOut` gamma
    /// or 0.1 gamma. A cap is 0, which pauses the deposit, or at least 0.1 gamma.
    function mintGamma(
        bytes32 hotkey,
        uint16 netuid,
        uint64 amount,
        uint64 minAmountOut,
        bool hasDailySpendCap,
        uint64 dailySpendCap
    ) external;

    /// Burns up to `alphaAmount` of the caller's stake on `originHotkey` and credits its gamma
    /// as `mintGamma` does, to the deposit at `destinationHotkey`.
    function mintGammaWithStake(
        bytes32 originHotkey,
        bytes32 destinationHotkey,
        uint16 netuid,
        uint64 alphaAmount,
        uint64 minAmountOut,
        bool hasDailySpendCap,
        uint64 dailySpendCap
    ) external;

    /// Moves up to `amount` gamma from the caller's deposit at `originHotkey` to
    /// `destinationHotkey`: the whole balance, which closes the deposit, or at least 0.1 gamma
    /// leaving at least as much. A destination with no deposit opens with the origin's daily
    /// spend cap, and one with a deposit must have a cap no looser than the origin's.
    function moveGamma(
        bytes32 originHotkey,
        bytes32 destinationHotkey,
        uint16 netuid,
        uint64 amount
    ) external;

    /// Closes the caller's empty deposit at `hotkey`.
    function closeGammaDeposit(bytes32 hotkey, uint16 netuid) external;

    /// Sets the daily spend cap of the caller's deposit at `hotkey`: 0, which pauses it, or at
    /// least 0.1 gamma; no cap removes it.
    function setGammaDepositDailySpendCap(
        bytes32 hotkey,
        uint16 netuid,
        bool hasDailySpendCap,
        uint64 dailySpendCap
    ) external;

    /// Spends `amount` of the deposit whose hotkey is the caller at `service`, a hotkey with a
    /// service on `netuid`: at least 0.1 gamma unless it empties the deposit, which stays open,
    /// and within what the daily spend cap allows now. Adds it to what the caller has spent
    /// there. Costs gas, unlike the native spend.
    function spendGamma(bytes32 service, uint16 netuid, uint64 amount) external;

    /// Moves up to `amount` gamma from the caller's balance to its deposit at `hotkey`, which
    /// must have `dailySpendCap` when it is given, or opens with it, or with no cap when it is
    /// not. The amount is the whole balance, or at least 0.1 gamma leaving at least as much.
    function depositGamma(
        bytes32 hotkey,
        uint16 netuid,
        uint64 amount,
        bool hasDailySpendCap,
        uint64 dailySpendCap
    ) external;

    /// Moves up to `amount` gamma from the caller's deposit at `hotkey` to its balance: the
    /// whole deposit, which closes it, or at least 0.1 gamma leaving at least as much.
    function withdrawGamma(
        bytes32 hotkey,
        uint16 netuid,
        uint64 amount
    ) external;

    /// Sends exactly `amount` gamma from the caller's balance, or its deposit at
    /// `originHotkey`, to another coldkey's balance, or its deposit at `destinationHotkey`: at
    /// least 0.1 gamma, leaving none, which closes the origin deposit, or at least as much. A
    /// deposit that does not exist opens with no daily spend cap, only while the receiver holds
    /// fewer than 32 across subnets, has no coldkey swap announced or disputed, and is not the
    /// reserved destination of one.
    function transferGamma(
        bytes32 destinationColdkey,
        bool hasOriginHotkey,
        bytes32 originHotkey,
        bool hasDestinationHotkey,
        bytes32 destinationHotkey,
        uint16 netuid,
        uint64 amount
    ) external;

    /// Sets the service of the caller's hotkey on `netuid`: the url, at most 256 bytes, where
    /// it describes its services. For a nonempty url, the hotkey needs a validator permit
    /// there, or must be the subnet owner's hotkey with the caller the subnet owner. An empty
    /// url removes it.
    function setService(uint16 netuid, bytes32 hotkey, string calldata url) external;

    /// The deposit at `hotkey` and what its hotkey can spend from it now; `exists` is false
    /// when there is none.
    function getGammaDeposit(
        uint16 netuid,
        bytes32 hotkey
    )
        external
        view
        returns (
            bool exists,
            bytes32 coldkey,
            uint64 balance,
            bool hasDailySpendCap,
            uint64 dailySpendCap,
            uint64 spendable
        );

    /// The hotkeys holding `coldkey`'s deposits, at most 64.
    function getGammaDepositHotkeys(
        uint16 netuid,
        bytes32 coldkey
    ) external view returns (bytes32[] memory hotkeys);

    /// `coldkey`'s gamma held at no hotkey.
    function getGammaBalance(
        uint16 netuid,
        bytes32 coldkey
    ) external view returns (uint64);

    /// The url of `hotkey`'s service on `netuid`; `exists` is false when it has none.
    function getService(
        uint16 netuid,
        bytes32 hotkey
    ) external view returns (bool exists, bytes memory url);

    /// The gamma `hotkey` has spent at `service`.
    function getGammaSpent(
        uint16 netuid,
        bytes32 service,
        bytes32 hotkey
    ) external view returns (uint64);

    /// Whether gamma is on network-wide; whether it is on for a subnet is
    /// `ISubnet.getSubnetGammaEnabled`.
    function getGammaEnabled() external view returns (bool);

    /// The alpha burned, TAO value in rao and gamma `mintGamma` would mint for `amount` at the
    /// subnet's current pool. Fails, with no return data, where the mint would, except that
    /// only the mint checks the caller's TAO, the deposit and `minAmountOut`.
    function simMintGamma(
        uint16 netuid,
        uint64 amount
    ) external view returns (uint64 alpha, uint64 value, uint64 gamma);

    /// `alphaAmount` and the TAO value in rao and gamma of burning it now. Fails, with no
    /// return data, where the mint would, except that it reads no stake: the mint burns at most
    /// the caller's stake and prices what it burns, and only the mint checks the deposit and
    /// `minAmountOut`.
    function simMintGammaWithStake(
        uint16 netuid,
        uint64 alphaAmount
    ) external view returns (uint64 alpha, uint64 value, uint64 gamma);
}
