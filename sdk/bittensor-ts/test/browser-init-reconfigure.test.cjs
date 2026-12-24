const test = require('node:test')
const assert = require('node:assert/strict')
const path = require('node:path')
const { pathToFileURL } = require('node:url')

async function loadBrowserEntry(tag) {
  const href = pathToFileURL(path.join(__dirname, '..', 'dist', 'browser.mjs')).href
  return import(`${href}?reconf=${tag}-${Date.now()}`)
}

test('M7: configureBrowserWasm resets wasmSync and prevents stale overlapping initBrowser completions', async () => {
  const browser = await loadBrowserEntry('stale-sync')
  let resolveSlow
  const slowGate = new Promise((resolve) => { resolveSlow = resolve })

  // 1. Initialize with module A and verify sync WASM + policy binding work.
  browser.configureBrowserWasm(async () => ({
    default: async () => undefined,
    coreVersion: () => 'v-first',
    policyEvaluate: () => JSON.stringify({ version: 1, value: 111 }),
  }))
  await browser.initBrowser()
  assert.equal(browser.coreVersion(), 'v-first')
  assert.equal(browser.evaluatePolicy('protected.delay', { raw: '1m', block_time: 12 }), 111)

  // 2. Reconfigure with a slow loader B: wasmSync and policy MUST reset immediately before B settles.
  browser.configureBrowserWasm(async () => {
    await slowGate
    return {
      default: async () => undefined,
      coreVersion: () => 'v-slow-stale',
      policyEvaluate: () => JSON.stringify({ version: 1, value: 999 }),
    }
  })
  assert.throws(() => browser.coreVersion(), /Call await initBrowser\(\)/)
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

  // 4. Resolve obsolete loader B: it MUST NOT overwrite current wasmSync or policyEvaluate.
  resolveSlow()
  await slowPromise
  assert.equal(browser.coreVersion(), 'v-current')
  assert.equal(browser.evaluatePolicy('protected.delay', { raw: '1m', block_time: 12 }), 222)

  // 5. Partial mock loader lacking policyEvaluate clears WASM policy and falls back cleanly to native.
  browser.configureBrowserWasm(async () => ({
    default: async () => undefined,
    coreVersion: () => 'v-partial',
  }))
  await browser.initBrowser()
  assert.equal(browser.coreVersion(), 'v-partial')
  assert.equal(browser.evaluatePolicy('protected.delay', { raw: '1m', block_time: 12 }), 5)
})
