// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

address constant IPERSONHOOD_ADDRESS = 0x0000000000000000000000000000000000000816;

interface IPersonhood {
    /// Returns `(valid, personId, expiresAt)` for `(attester, coldkey)`.
    /// `valid` is true iff a row exists and is not expired at the current block.
    /// `personId == bytes32(0)` indicates no row exists; `expiresAt == 0` indicates no expiry.
    function getAttestation(bytes32 attester, bytes32 coldkey) external view returns (
        bool valid,
        bytes32 personId,
        uint64 expiresAt
    );
}
