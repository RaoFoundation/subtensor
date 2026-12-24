const test = require('node:test')
const assert = require('node:assert/strict')
const path = require('node:path')
const { pathToFileURL } = require('node:url')

async function loadBrowserEntry(tag) {
  const href = pathToFileURL(path.join(__dirname, '..', 'dist', 'browser.mjs')).href
  return import(`${href}?r17=${tag}-${Date.now()}`)
}

test('M-2 + M-3: browser instances, nested objects, generators, default export, and caller callback isolation', async () => {
  const nodeSdk = require('../dist/index')
  const browser = await loadBrowserEntry('scope-m2-m3')

  const wasmOps = []
  browser.configureBrowserWasm(async () => ({
    default: async () => undefined,
    coreVersion: () => 'v-r17-wasm',
    policyEvaluate: (operation, inputJson) => {
      wasmOps.push(operation)
      if (operation === 'protected.delay') {
        return JSON.stringify({ version: 1, value: 777 })
      }
      if (operation === 'financial.fee.leaves') {
        return JSON.stringify({ version: 1, value: [['WasmPallet', 'wasm_call']] })
      }
      if (operation === 'transaction.multisig_members') {
        const parsed = JSON.parse(inputJson)
        if (parsed.threshold === 99) {
          return JSON.stringify({ version: 1, value: true })
        }
        throw new Error('wasm-rejected-multisig')
      }
      return nodeSdk.policyEvaluate(operation, inputJson)
    },
  }))
  await browser.initBrowser()

  // M-2 (default export): must NOT leak unwrapped `sdk.default` and must share wrapped exports.
  assert.equal('default' in browser.default, false)
  assert.equal(browser.default.parseDelayToBlocks, browser.parseDelayToBlocks)
  assert.equal(browser.default.SdkPreferences, browser.SdkPreferences)
  assert.equal(browser.default.parseDelayToBlocks('1m', 12), 777)

  // M-2 + M-3 (returned class instance + nested object + constructor callback object):
  // `new browser.SdkPreferences(store)` wraps both the instance and its nested `multisigs`
  // `NamedBook` in browser WASM scope, while caller callbacks on `store` restore caller scope!
  const backing = new Map()
  let readNodeBeforeAwait = null
  let readNodeAfterAwait = null
  let readBrowserInCb = null
  let writeNodeInCb = null
  const callerStore = {
    async read(key) {
      readNodeBeforeAwait = nodeSdk.parseDelayToBlocks('1m', 12)
      readBrowserInCb = browser.parseDelayToBlocks('1m', 12)
      await Promise.resolve()
      readNodeAfterAwait = nodeSdk.parseDelayToBlocks('1m', 12)
      return backing.get(key)
    },
    async write(key, value) {
      writeNodeInCb = nodeSdk.parseDelayToBlocks('1m', 12)
      backing.set(key, value)
    },
  }
  const browserPrefs = new browser.SdkPreferences(callerStore)
  assert.equal(browserPrefs instanceof browser.SdkPreferences, true)
  // WASM mock accepts threshold=99 (and rejects threshold=2) so only WASM scope succeeds here.
  await browserPrefs.multisigs.put({ name: 'wasm-msig', signatories: ['a', 'b'], threshold: 99 })
  assert.equal(wasmOps.includes('transaction.multisig_members'), true)
  assert.equal(readNodeBeforeAwait, 5, 'Node SDK in store.read before await must use native policy')
  assert.equal(readNodeAfterAwait, 5, 'Node SDK in store.read after await must use native policy')
  assert.equal(readBrowserInCb, 777, 'Browser SDK in store.read must still use WASM policy')
  assert.equal(writeNodeInCb, 5, 'Node SDK in store.write must use native policy')
  // Confirm WASM rejection path also runs on subsequent calls on the same returned instance.
  assert.throws(
    () => browserPrefs.multisigs.put({ name: 'bad-msig', signatories: ['a', 'b'], threshold: 2 }),
    /invalid multisig signer set or threshold/,
  )

  // Node SDK instance stays completely isolated on native policy (accepts normal threshold=2).
  const nodeBacking = new Map()
  const nodePrefs = new nodeSdk.SdkPreferences({
    async read(key) { return nodeBacking.get(key) },
    async write(key, value) { nodeBacking.set(key, value) },
  })
  const wasmCountBeforeNode = wasmOps.length
  await nodePrefs.multisigs.put({
    name: 'node-msig',
    signatories: ['5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY', '5FHneW46xGXgs5mUiveU4sbTyGBzmstUspZC92UhjJM694ty'],
    threshold: 2,
  })
  assert.equal(wasmOps.length, wasmCountBeforeNode, 'Node SdkPreferences must not invoke browser WASM policy')

  // M-2 (exported generator): iterating `browser.iterCallLeaves(...)` runs `.next()` inside
  // browser WASM scope while `nodeSdk.iterCallLeaves(...)` stays on native policy!
  const browserLeaves = [...browser.iterCallLeaves({ pallet: 'System', call: 'remark', params: {} })]
  assert.deepEqual(browserLeaves, [['WasmPallet', 'wasm_call']])
  const nodeLeaves = [...nodeSdk.iterCallLeaves({ pallet: 'System', call: 'remark', params: {} })]
  assert.deepEqual(nodeLeaves, [['System', 'remark']])

  // M-3 (top-level async callback isolation): calling Node SDK inside a user callback passed to
  // `browser.encodeIntentCall` MUST see native policy (5), NOT leaked WASM policy (777),
  // while calling `browser.*` inside the same callback still uses WASM policy (777)!
  let nodeValueInCallback = null
  let browserValueInCallback = null
  const encoded = await browser.encodeIntentCall(
    { pallet: 'System', call: 'remark', params: { remark: '0x01' } },
    async (pallet, call, params) => {
      await Promise.resolve()
      nodeValueInCallback = nodeSdk.parseDelayToBlocks('1m', 12)
      browserValueInCallback = browser.parseDelayToBlocks('1m', 12)
      assert.equal(pallet, 'System')
      assert.equal(call, 'remark')
      assert.equal(params.remark, '0x01')
      return new Uint8Array([0xaa, 0xbb])
    },
  )
  assert.deepEqual(encoded, new Uint8Array([0xaa, 0xbb]))
  assert.equal(nodeValueInCallback, 5, 'Node SDK inside browser-invoked user callback must use native policy')
  assert.equal(browserValueInCallback, 777, 'Browser SDK inside user callback must still use WASM policy')

  // M-2 + M-3 (returned Client instance + `set` trap preserving caller scope on assigned callbacks):
  let assignedCallbackNodeBlocks = null
  const client = new browser.Client('local')
  assert.equal(client instanceof browser.Client, true)
  client.customHook = async () => {
    assignedCallbackNodeBlocks = nodeSdk.parseDelayToBlocks('1m', 12)
    return 'ok'
  }
  assert.equal(await client.customHook(), 'ok')
  assert.equal(assignedCallbackNodeBlocks, 5)
  await client.close()
})

test('M-4: setDefaultBrowserWasmLoader preserves configuredLoader and initBrowser(loader) honors explicit loader', async () => {
  const browser = await loadBrowserEntry('lifecycle-m4')

  const loaderA = async () => ({
    default: async () => undefined,
    coreVersion: () => 'v-loader-A',
    policyEvaluate: () => JSON.stringify({ version: 1, value: 101 }),
  })
  const loaderB = async () => ({
    default: async () => undefined,
    coreVersion: () => 'v-loader-B',
    policyEvaluate: () => JSON.stringify({ version: 1, value: 202 }),
  })
  const loaderC = async () => ({
    default: async () => undefined,
    coreVersion: () => 'v-loader-C',
    policyEvaluate: () => JSON.stringify({ version: 1, value: 303 }),
  })

  browser.configureBrowserWasm(loaderA)
  await browser.initBrowser()
  assert.equal(browser.coreVersion(), 'v-loader-A')
  assert.equal(browser.parseDelayToBlocks('1m', 12), 101)

  // Re-evaluating `dist/browser.mjs` (which calls `setDefaultBrowserWasmLoader`) MUST NOT reset
  // or wipe an explicitly configured custom loader!
  const browserReloaded = await loadBrowserEntry('lifecycle-m4-reload')
  assert.equal(browserReloaded.coreVersion(), 'v-loader-A')
  assert.equal(browserReloaded.parseDelayToBlocks('1m', 12), 101)

  // Passing an explicit different loader to `initBrowser(loaderB)` MUST switch to loaderB!
  await browser.initBrowser(loaderB)
  assert.equal(browser.coreVersion(), 'v-loader-B')
  assert.equal(browser.parseDelayToBlocks('1m', 12), 202)

  // Same for `loadBrowser(loaderC)`.
  await browser.loadBrowser(loaderC)
  assert.equal(browser.coreVersion(), 'v-loader-C')
  assert.equal(browser.parseDelayToBlocks('1m', 12), 303)
})
