'use strict'

const assert = require('node:assert/strict')
const test = require('node:test')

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

  const stubReject = (name) => async () => {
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
  require.cache[nativeCjsPath] = {
    id: nativeCjsPath,
    filename: nativeCjsPath,
    loaded: true,
    exports: fakeNative,
  }

  try {
    const { CryptoError } = require(errorsPath)
    const pq = require(pqPath)
    const z32 = Buffer.alloc(32)
    const z64 = Buffer.alloc(64)
    const z20 = Buffer.alloc(20)
    const mnemonic = 'abandon '.repeat(11) + 'about'
    const calls = [
      ['migrateProof', [z32, z32, 0, z32]],
      ['proveMnemonicMigration', [mnemonic, z32, 0, z32]],
      ['proveLedgerMigration', [z64, [44, 354, 0, 0, 0], z32, z32, 0, z32]],
      ['proveEvmMigration', [z64, [44, 60, 0, 0, 0], z20, z32, 0, z32]],
      ['proveLedgerMnemonicMigration', [mnemonic, [44, 354, 0, 0, 0], z32, z32, 0, z32]],
      ['proveEvmMnemonicMigration', [mnemonic, [44, 60, 0, 0, 0], z20, z32, 0, z32]],
    ]
    assert.equal(pq.PQ_PROVER_ENABLED, false)
    for (const [fn, args] of calls) {
      await assert.rejects(() => pq[fn](...args), (err) => err instanceof CryptoError)
      await assert.rejects(() => fakeNative[fn](...args), /\[BITTENSOR_CORE:CRYPTO\]/)
    }
  } finally {
    for (const [key, entry] of saved.entries()) {
      if (entry) require.cache[key] = entry
      else delete require.cache[key]
    }
  }
})
