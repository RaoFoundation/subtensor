# Hyperlane sources

Copied from https://github.com/hyperlane-xyz/hyperlane-monorepo, tag `@hyperlane-xyz/core@12.4.0`,
`solidity/contracts/` (license MIT OR Apache-2.0), on 2026-12-21. Only the files that
`RailsIsm` builds on: the message-id multisig module and what it imports.

One change: `libs/CheckpointLib.sol` takes `toEthSignedMessageHash` from OpenZeppelin 5's
`MessageHashUtils` instead of `ECDSA`, where OpenZeppelin 4 had it.
