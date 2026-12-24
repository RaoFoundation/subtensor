'use strict'

const test = require('node:test')
const assert = require('node:assert/strict')
const path = require('node:path')

const distDir = path.resolve(__dirname, '..', 'dist')
const nativePath = require.resolve(path.join(distDir, 'native.js'))
const pqMigrationPath = require.resolve(path.join(distDir, 'pq-migration.js'))
const { CryptoError } = require(path.join(distDir, 'errors.js'))

const PROVER_CALLS = [
  ['migrateProof', (mod) => mod.migrateProof(Buffer.alloc(32), Buffer.alloc(32), 0, Buffer.alloc(32))],
  ['proveMnemonicMigration', (mod) => mod.proveMnemonicMigration('abandon '.repeat(11) + 'about', Buffer.alloc(32), 0, Buffer.alloc(32))],
  ['proveLedgerMigration', (mod) => mod.proveLedgerMigration(Buffer.alloc(64), [44, 354, 0, 0, 0], Buffer.alloc(32), Buffer.alloc(32), 0, Buffer.alloc(32))],
  ['proveEvmMigration', (mod) => mod.proveEvmMigration(Buffer.alloc(64), [44, 60, 0, 0, 0], Buffer.alloc(20), Buffer.alloc(32), 0, Buffer.alloc(32))],
  ['proveLedgerMnemonicMigration', (mod) => mod.proveLedgerMnemonicMigration('abandon '.repeat(11) + 'about', [44, 354, 0, 0, 0], Buffer.alloc(32), Buffer.alloc(32), 0, Buffer.alloc(32))],
  ['proveEvmMnemonicMigration', (mod) => mod.proveEvmMnemonicMigration('abandon '.repeat(11) + 'about', [44, 60, 0, 0, 0], Buffer.alloc(20), Buffer.alloc(32), 0, Buffer.alloc(32))],
]

function loadPqMigrationWithMockNative(mockNative) {
  const prevNative = require.cache[nativePath]
  const prevPq = require.cache[pqMigrationPath]
  const stubClass = {}
  const baseNative = {
    NativeSlhPqMigrationKeypair: stubClass,
    NativeSlhPqMigrationSigner: stubClass,
    NativeMlDsa44PqMigrationKeypair: stubClass,
    NativeMlDsa44PqMigrationSigner: stubClass,
    ...mockNative,
  }
  require.cache[nativePath] = {
    id: nativePath,
    filename: nativePath,
    loaded: true,
    exports: { __esModule: true, default: baseNative },
  }
  delete require.cache[pqMigrationPath]
  try {
    return require(pqMigrationPath)
  } finally {
    if (prevNative) require.cache[nativePath] = prevNative
    else delete require.cache[nativePath]
    if (prevPq) require.cache[pqMigrationPath] = prevPq
    else delete require.cache[pqMigrationPath]
  }
}

test('pq prover wrappers reject with clear CryptoError when pqProverEnabled() is false', async () => {
  const mod = loadPqMigrationWithMockNative({
    pqProverEnabled: () => false,
  })
  assert.equal(mod.PQ_PROVER_ENABLED, false)
  assert.equal(mod.pqProverEnabled(), false)

  for (const [name, invoke] of PROVER_CALLS) {
    await assert.rejects(
      () => invoke(mod),
      (err) => {
        assert.ok(err instanceof CryptoError, `${name} should reject with CryptoError`)
        assert.equal(err.code, 'CRYPTO')
        assert.match(err.message, new RegExp(name))
        assert.match(err.message, /pq-prover/)
        return true
      },
    )
  }
})

test('pq prover wrappers reject cleanly if native function is absent even when pqProverEnabled() is true', async () => {
  const mod = loadPqMigrationWithMockNative({
    pqProverEnabled: () => true,
  })
  for (const [name, invoke] of PROVER_CALLS) {
    await assert.rejects(
      () => invoke(mod),
      (err) => err instanceof CryptoError && err.message.includes(name) && err.message.includes('pq-prover'),
    )
  }
})

test('pq prover wrappers forward to native functions when pq-prover is enabled', async () => {
  const seen = []
  const stubs = { pqProverEnabled: () => true }
  for (const [name] of PROVER_CALLS) {
    stubs[name] = async (...args) => {
      seen.push({ name, argc: args.length })
      return Buffer.from(name)
    }
  }
  const mod = loadPqMigrationWithMockNative(stubs)
  for (const [name, invoke] of PROVER_CALLS) {
    const out = await invoke(mod)
    assert.deepEqual(out, Buffer.from(name))
  }
  assert.equal(seen.length, PROVER_CALLS.length)
})
