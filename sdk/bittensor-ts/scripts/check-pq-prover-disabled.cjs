#!/usr/bin/env node
'use strict'

/**
 * Shared verifier for native addon capabilities (enabled and disabled PQ-prover builds).
 * Used by verify-ts-native.sh, smoke-test-ts-tarballs.cjs, and pq-prover-disabled.test.cjs (L25).
 */

const assert = require('node:assert/strict')
const path = require('node:path')

function disabledProverCases() {
  const z32 = Buffer.alloc(32)
  const z64 = Buffer.alloc(64)
  const z20 = Buffer.alloc(20)
  const mnemonic = 'abandon '.repeat(11) + 'about'
  return [
    ['migrateProof', [z32, z32, 0, z32]],
    ['proveMnemonicMigration', [mnemonic, z32, 0, z32]],
    ['proveLedgerMigration', [z64, [44, 354, 0, 0, 0], z32, z32, 0, z32]],
    ['proveEvmMigration', [z64, [44, 60, 0, 0, 0], z20, z32, 0, z32]],
    ['proveLedgerMnemonicMigration', [mnemonic, [44, 354, 0, 0, 0], z32, z32, 0, z32]],
    ['proveEvmMnemonicMigration', [mnemonic, [44, 60, 0, 0, 0], z20, z32, 0, z32]],
  ]
}

function enabledProverInvalidArgCases() {
  const bad1 = Buffer.alloc(1)
  const z32 = Buffer.alloc(32)
  const z20 = Buffer.alloc(20)
  const mnemonic = 'abandon '.repeat(11) + 'about'
  return [
    ['migrateProof', [bad1, z32, 0, z32], /mini secret must be 32 bytes/i],
    ['proveMnemonicMigration', [mnemonic, z32, 0, bad1], /address must be 32 bytes/i],
    ['proveLedgerMigration', [bad1, [44, 354, 0, 0, 0], z32, z32, 0, z32], /BIP39 seed must be 64 bytes/i],
    ['proveEvmMigration', [bad1, [44, 60, 0, 0, 0], z20, z32, 0, z32], /BIP39 seed must be 64 bytes/i],
    ['proveLedgerMnemonicMigration', [mnemonic, [44, 354, 0, 0, 0], bad1, z32, 0, z32], /address must be 32 bytes/i],
    ['proveEvmMnemonicMigration', [mnemonic, [44, 60, 0, 0, 0], bad1, z32, 0, z32], /H160 address must be 20 bytes/i],
  ]
}

async function assertNativeCapabilities({
  native, expectPq = false, sdk = null, CryptoError = sdk?.CryptoError, nativeCalls = null,
} = {}) {
  assert.equal(typeof native.bindingVersion(), 'string')
  assert.equal(native.ledgerEnabled(), true)
  assert.equal(native.pqProverEnabled(), expectPq)
  if (sdk) {
    assert.equal(sdk.PQ_PROVER_ENABLED, expectPq)
    if (typeof sdk.pqProverEnabled === 'function') assert.equal(sdk.pqProverEnabled(), expectPq)
  }
  if (expectPq) {
    // L1 + L8: verify all 6 prover entrypoints exist and execute the compiled-in
    // #[cfg(feature = "pq-prover")] input validation path (not the disabled stub).
    for (const [fn, args, expectedRe] of enabledProverInvalidArgCases()) {
      assert.equal(typeof native[fn], 'function', `expected native.${fn} when pqProverEnabled() is true`)
      await assert.rejects(
        () => Promise.resolve().then(() => native[fn](...args)),
        (err) => {
          const msg = String(err?.message ?? err)
          return expectedRe.test(msg) && !/unavailable on this platform|built without the pq-prover/i.test(msg)
        },
        `expected compiled-in pq-prover input validation error on native.${fn}`,
      )
    }
    return
  }
  if (sdk) {
    for (const [fn, args] of disabledProverCases()) {
      const before = nativeCalls ? nativeCalls.length : 0
      await assert.rejects(() => sdk[fn](...args), (err) => err instanceof CryptoError)
      if (nativeCalls) assert.equal(nativeCalls.length, before, `JS wrapper ${fn} should reject without calling native.${fn}`)
    }
  }
  for (const [fn, args] of disabledProverCases()) {
    await assert.rejects(() => native[fn](...args), (err) => String(err?.message ?? err).includes('[BITTENSOR_CORE:CRYPTO]'))
  }
}

const assertPqProverDisabled = (opts = {}) => assertNativeCapabilities({ ...opts, expectPq: false })

if (require.main === module) {
  const addonPath = process.argv[2]
  const expectPq = process.argv[3] === 'true'
  if (!addonPath || (process.argv[3] !== undefined && process.argv[3] !== 'true' && process.argv[3] !== 'false')) {
    console.error('Usage: check-pq-prover-disabled.cjs <addon-path> [expectPq(true|false)]')
    process.exit(2)
  }
  const addon = require(path.resolve(addonPath))
  assertNativeCapabilities({ native: addon, expectPq })
    .then(() => console.log('Verified native capabilities in', addonPath, 'arch=', process.arch, 'pqProver=', expectPq, 'bindingVersion=', addon.bindingVersion()))
    .catch((err) => { console.error(err); process.exit(1) })
}

module.exports = { assertNativeCapabilities, assertPqProverDisabled, disabledProverCases }
