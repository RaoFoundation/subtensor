'use strict'

const assert = require('node:assert/strict')
const test = require('node:test')
const { assertPqProverDisabled } = require('../scripts/check-pq-prover-disabled.cjs')

test('pq-migration wrappers and native stubs reject cleanly when pqProverEnabled() is false (darwin-x64)', async () => {
  const nativeCjsPath = require.resolve('../native.cjs')
  const nativeTsPath = require.resolve('../dist/native.js')
  const pqPath = require.resolve('../dist/pq-migration.js')
  const errorsPath = require.resolve('../dist/errors.js')

  const realNative = require(nativeCjsPath)
  const saved = new Map()
  for (const key of [nativeCjsPath, nativeTsPath, pqPath]) {
    saved.set(key, require.cache[key])
    delete require.cache[key]
  }

  const nativeCalls = []
  const stubReject = (name) => async () => {
    nativeCalls.push(name)
    throw new Error(`[BITTENSOR_CORE:CRYPTO] PQ migration proving (${name}) is unavailable on this platform`)
  }
  const fakeNative = {
    ...realNative,
    pqProverEnabled: () => false,
    migrateProof: stubReject('migrateProof'),
    proveMnemonicMigration: stubReject('proveMnemonicMigration'),
    proveLedgerMigration: stubReject('proveLedgerMigration'),
    proveEvmMigration: stubReject('proveEvmMigration'),
    proveLedgerMnemonicMigration: stubReject('proveLedgerMnemonicMigration'),
    proveEvmMnemonicMigration: stubReject('proveEvmMnemonicMigration'),
  }
  require.cache[nativeCjsPath] = { id: nativeCjsPath, filename: nativeCjsPath, loaded: true, exports: fakeNative }

  try {
    const { CryptoError } = require(errorsPath)
    const pq = require(pqPath)
    await assertPqProverDisabled({ native: fakeNative, sdk: pq, CryptoError, nativeCalls })
    assert.equal(nativeCalls.length, 6)
  } finally {
    for (const [key, entry] of saved.entries()) {
      if (entry) require.cache[key] = entry
      else delete require.cache[key]
    }
  }
})
