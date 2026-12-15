#!/usr/bin/env node
// Derives the classical CI key with the exact call the JS proposal script
// used: new Keyring({ type: "sr25519" }).addFromUri(process.env.CI_SEED).
// propose-upgrade-multisig.py runs this and reads the result from stdout
// (captured in memory, never logged). Exit 3 = addFromUri rejected CI_SEED.
const { Keyring } = require("@polkadot/api");
const { u8aEq, u8aToHex } = require("@polkadot/util");
const { cryptoWaitReady } = require("@polkadot/util-crypto");

// encodePkcs8() layout (@polkadot/keyring pair/defaults.js, generation 3).
const PAIR_HDR = new Uint8Array([48, 83, 2, 1, 1, 48, 5, 6, 3, 43, 101, 112, 4, 34, 4, 32]);
const PAIR_DIV = new Uint8Array([161, 35, 3, 33, 0]);

async function main() {
  const seedPhrase = process.env.CI_SEED;
  if (!seedPhrase) {
    console.error("CI_SEED environment variable is not set");
    process.exit(1);
  }

  await cryptoWaitReady();

  const keyring = new Keyring({ type: "sr25519" });
  let pair;
  try {
    pair = keyring.addFromUri(seedPhrase);
  } catch {
    process.exit(3);
  }

  const pkcs8 = pair.encodePkcs8();
  const secretKey = pkcs8.subarray(16, 80);
  if (
    pkcs8.length !== 117 ||
    !u8aEq(pkcs8.subarray(0, 16), PAIR_HDR) ||
    !u8aEq(pkcs8.subarray(80, 85), PAIR_DIV) ||
    !u8aEq(pkcs8.subarray(85), pair.publicKey)
  ) {
    console.error("unexpected @polkadot/keyring PKCS8 layout");
    process.exit(1);
  }
  process.stdout.write(
    JSON.stringify({
      address: pair.address,
      publicKey: u8aToHex(pair.publicKey),
      secretKey: u8aToHex(secretKey),
    })
  );
}

main().catch(() => {
  console.error("JS keyring derivation failed");
  process.exit(1);
});
