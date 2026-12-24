const test = require('node:test')
const assert = require('node:assert/strict')
const path = require('node:path')
const { pathToFileURL } = require('node:url')

async function loadBrowserEntry(tag) {
  const href = pathToFileURL(path.join(__dirname, '..', 'dist', 'browser.mjs')).href
  return import(`${href}?reconf=${tag}-${Date.now()}`)
}

test('M7 + M12 + M14 + L10: configureBrowserWasm resets wasmSync/policy immediately, isolates Node SDK policy, and retries after rejection', async () => {
  const nodeSdk = require('../dist/index')
  const policyWasm = require('../dist/policy-wasm')
  const browser = await loadBrowserEntry('stale-sync')
  let resolveSlow
  const slowGate = new Promise((resolve) => { resolveSlow = resolve })

  // 1. Initialize browser with module A: browser uses WASM A for both direct AND
  // re-exported policy-dependent helpers (M-6), while Node SDK stays isolated on native (M12).
  browser.configureBrowserWasm(async () => ({
    default: async () => undefined,
    coreVersion: () => 'v-first',
    policyEvaluate: () => JSON.stringify({ version: 1, value: 111 }),
  }))
  await browser.initBrowser()
  assert.equal(browser.coreVersion(), 'v-first')
  assert.equal(browser.evaluatePolicy('protected.delay', { raw: '1m', block_time: 12 }), 111)
  assert.equal(browser.accountCryptoType(1, 'standard'), 111)
  assert.equal(browser.default.accountCryptoType(1, 'standard'), 111)
  assert.equal(browser.parseDelayToBlocks('1m', 12), 111)
  assert.equal(nodeSdk.evaluatePolicy('protected.delay', { raw: '1m', block_time: 12 }), 5)
  assert.equal(nodeSdk.accountCryptoType(1, 'standard'), 1)
  assert.equal(nodeSdk.parseDelayToBlocks('1m', 12), 5)

  // 2. Reconfigure with a slow loader B: wasmSync AND WASM policy MUST reset immediately before B settles (L10).
  browser.configureBrowserWasm(async () => {
    await slowGate
    return {
      default: async () => undefined,
      coreVersion: () => 'v-slow-stale',
      policyEvaluate: () => JSON.stringify({ version: 1, value: 999 }),
    }
  })
  assert.throws(() => browser.coreVersion(), /Call await initBrowser\(\)/)
  assert.equal(policyWasm.getPolicyWasm(), undefined)
  assert.equal(browser.evaluatePolicy('protected.delay', { raw: '1m', block_time: 12 }), 5)
  assert.equal(browser.accountCryptoType(1, 'standard'), 1)
  const slowPromise = browser.initBrowser()

  // 3. Reconfigure again with fast loader C and await it while B is still pending.
  browser.configureBrowserWasm(async () => ({
    default: async () => undefined,
    coreVersion: () => 'v-current',
    policyEvaluate: () => JSON.stringify({ version: 1, value: 222 }),
  }))
  await browser.initBrowser()
  assert.equal(browser.coreVersion(), 'v-current')
  assert.equal(browser.evaluatePolicy('protected.delay', { raw: '1m', block_time: 12 }), 222)
  assert.equal(browser.accountCryptoType(1, 'standard'), 222)

  // 4. Resolve obsolete loader B: it MUST NOT overwrite current wasmSync or policyEvaluate.
  resolveSlow()
  await slowPromise
  assert.equal(browser.coreVersion(), 'v-current')
  assert.equal(browser.evaluatePolicy('protected.delay', { raw: '1m', block_time: 12 }), 222)
  assert.equal(browser.accountCryptoType(1, 'standard'), 222)

  // 5. M14: a rejected initBrowser() attempt clears wasmPromise so a subsequent retry succeeds without reconfiguring.
  let attempts = 0
  browser.configureBrowserWasm(async () => {
    attempts += 1
    if (attempts === 1) throw new Error('transient wasm fetch failure')
    return {
      default: async () => undefined,
      coreVersion: () => 'v-retried',
      policyEvaluate: () => JSON.stringify({ version: 1, value: 333 }),
    }
  })
  await assert.rejects(() => browser.initBrowser(), /transient wasm fetch failure/)
  await browser.initBrowser()
  assert.equal(attempts, 2)
  assert.equal(browser.coreVersion(), 'v-retried')
  assert.equal(browser.evaluatePolicy('protected.delay', { raw: '1m', block_time: 12 }), 333)
  assert.equal(browser.accountCryptoType(1, 'standard'), 333)
  assert.equal(nodeSdk.accountCryptoType(1, 'standard'), 1)

  // 6. Partial mock loader lacking policyEvaluate clears WASM policy and falls back cleanly to native.
  browser.configureBrowserWasm(async () => ({
    default: async () => undefined,
    coreVersion: () => 'v-partial',
  }))
  await browser.initBrowser()
  assert.equal(browser.coreVersion(), 'v-partial')
  assert.equal(policyWasm.getPolicyWasm(), undefined)
  assert.equal(browser.evaluatePolicy('protected.delay', { raw: '1m', block_time: 12 }), 5)
  assert.equal(browser.accountCryptoType(1, 'standard'), 1)
})
