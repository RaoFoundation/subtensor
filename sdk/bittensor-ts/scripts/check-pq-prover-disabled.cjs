#!/usr/bin/env node
'use strict'

/**
 * Shared verifier for disabled PQ-prover builds (darwin-x64 / ledger-only).
 * Used by verify-ts-native.sh, smoke-test-ts-tarballs.cjs, and pq-prover-disabled.test.cjs.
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

async function assertPqProverDisabled({ native, sdk = null, CryptoError = sdk?.CryptoError, nativeCalls = null } = {}) {
  assert.equal(typeof native.bindingVersion(), 'string')
  assert.equal(native.ledgerEnabled(), true)
  assert.equal(native.pqProverEnabled(), false)
  if (sdk) {
    assert.equal(sdk.PQ_PROVER_ENABLED, false)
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

if (require.main === module) {
  const addonPath = process.argv[2]
  if (!addonPath) {
    console.error('Usage: check-pq-prover-disabled.cjs <addon-path>')
    process.exit(2)
  }
  const addon = require(path.resolve(addonPath))
  assertPqProverDisabled({ native: addon })
    .then(() => console.log('Verified all 6 disabled-pq-prover native stubs in', addonPath, 'bindingVersion=', addon.bindingVersion()))
    .catch((err) => { console.error(err); process.exit(1) })
}

module.exports = { assertPqProverDisabled, disabledProverCases }
