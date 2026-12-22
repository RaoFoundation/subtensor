'use strict'

const assert = require('node:assert/strict')
const fs = require('node:fs')
const { createRequire } = require('node:module')
const os = require('node:os')
const path = require('node:path')
const test = require('node:test')
const { pathToFileURL } = require('node:url')

const sdk = require('../dist/index.js')
const browser = require('../dist/browser.js')
const { dispatchRead, listReads } = require('../dist/reads.js')
const { bindReadNamespace } = require('../dist/read-namespaces.js')
const { buildIntent, intentFromJSON, listIntentTools } = require('../dist/intents.js')
const { Balance } = require('../dist/balance.js')
const { fetchMetagraph } = require('../dist/metagraph.js')
const { utf8Text } = require('../dist/reads/base.js')
const golden = require('../../python/tests/fixtures/golden.json')

const alice = sdk.Keypair.fromUri('//Alice')
const bob = sdk.Keypair.fromUri('//Bob')
const charlie = sdk.Keypair.fromUri('//Charlie')

function goldenMetadataBytes() {
  const raw = Buffer.from(golden.metadata.v15_hex.slice(2), 'hex')
  const metadata = sdk.decodeOptionalOpaqueMetadata(raw)
  assert.ok(metadata)
  return metadata
}

async function ensureBrowserWasm() {
  const wasmPath = path.join(__dirname, '../dist/wasm/bittensor_core_wasm_bg.wasm')
  const jsPath = path.join(__dirname, '../dist/wasm/bittensor_core_wasm_bg.js')
  if (!fs.existsSync(wasmPath) || !fs.existsSync(jsPath)) return false
  await browser.initBrowser(async () => {
    const bindings = await import(pathToFileURL(jsPath).href)
    const { instance } = await WebAssembly.instantiate(
      fs.readFileSync(wasmPath),
      { './bittensor_core_wasm_bg.js': bindings },
    )
    bindings.__wbg_set_wasm(instance.exports)
    instance.exports.__wbindgen_start?.()
    const module = { ...bindings }
    delete module.default
    return module
  })
  return true
}

test('queryBatch and balances.getMany preserve duplicate addresses and key ordering', async () => {
  const client = new sdk.BrowserChainClient('local', { endpoint: 'http://127.0.0.1:9944' })
  const blockHash = `0x${'44'.repeat(32)}`
  const runtime = new sdk.Runtime(goldenMetadataBytes(), 419, 1, 42)
  const keyA = `0x${runtime.storageKey('System', 'Account', [alice.ss58Address]).toString('hex')}`
  const keyB = `0x${runtime.storageKey('System', 'Account', [bob.ss58Address]).toString('hex')}`
  const keyC = `0x${runtime.storageKey('System', 'Account', [charlie.ss58Address]).toString('hex')}`
  const accountEntry = runtime.storageEntry('System', 'Account')
  const defaultAccount = runtime.decode(accountEntry.valueType, accountEntry.defaultBytes, false)
  const encodedAccount = (free) => `0x${runtime.encodeId(accountEntry.valueTypeId, {
    ...defaultAccount,
    data: { ...defaultAccount.data, free },
  }).toString('hex')}`

  const rpcKeys = []
  client.finalizedHead = async () => blockHash
  client.runtimeAt = async () => runtime
  client.rpc = async (method, params = []) => {
    assert.equal(method, 'state_queryStorageAt')
    rpcKeys.push(params[0])
    return [{
      changes: [
        [keyB.toUpperCase(), encodedAccount(250n)],
        [keyC, null],
        [keyA, encodedAccount(500n)],
      ],
    }]
  }

  const batch = await client.queryBatch(
    sdk.storage.System.Account,
    [[alice.ss58Address], [alice.ss58Address], [bob.ss58Address], [charlie.ss58Address], [alice.ss58Address]],
  )
  assert.deepEqual(rpcKeys[0], [keyA, keyB, keyC])
  assert.equal(batch.length, 5)
  assert.equal(batch[0].data.free, 500)
  assert.equal(batch[1].data.free, 500)
  assert.equal(batch[2].data.free, 250)
  assert.equal(batch[3].data.free, 0)
  assert.equal(batch[4].data.free, 500)

  const manyDup = await client.balances.getMany([alice.ss58Address, alice.ss58Address])
  assert.equal(manyDup[alice.ss58Address].rao, 500n)

  const manyMixed = await client.balances.getMany([alice.ss58Address, bob.ss58Address, alice.ss58Address, charlie.ss58Address])
  assert.equal(manyMixed[alice.ss58Address].rao, 500n)
  assert.equal(manyMixed[bob.ss58Address].rao, 250n)
  assert.equal(manyMixed[charlie.ss58Address].rao, 0n)
})

test('package.json exports ./package.json and build:wasm cleans dist/wasm/.gitignore', () => {
  const pkgRoot = path.join(__dirname, '..')
  const pkg = JSON.parse(fs.readFileSync(path.join(pkgRoot, 'package.json'), 'utf8'))
  assert.equal(pkg.exports['./package.json'], './package.json')
  assert.equal(pkg.exports['./browser'].import, './dist/browser.mjs')
  assert.equal(Object.prototype.hasOwnProperty.call(pkg.exports['./browser'], 'default'), false)
  assert.match(pkg.scripts['build:wasm'], /\.gitignore/)

  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-sdk-pkg-'))
  try {
    const scope = path.join(tmp, 'node_modules', '@bittensor')
    fs.mkdirSync(scope, { recursive: true })
    fs.symlinkSync(pkgRoot, path.join(scope, 'sdk'), 'dir')
    const req = createRequire(path.join(tmp, 'consumer.cjs'))
    const resolvedPkg = req('@bittensor/sdk/package.json')
    assert.equal(resolvedPkg.name, '@bittensor/sdk')
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true })
  }
})

test('decodeExtrinsic accepts 0x-hex strings on Node and browser Runtime', async () => {
  const metadataBytes = goldenMetadataBytes()
  const runtime = new sdk.Runtime(metadataBytes, 419, 1, 42)
  const callData = runtime.composeCall('System', 'remark', { remark: Buffer.from('hex-extrinsic') })
  const payload = runtime.signaturePayload(callData, {
    era: '00',
    nonce: 3n,
    tip: 0n,
    genesisHash: Buffer.alloc(32, 1),
    eraBlockHash: Buffer.alloc(32, 1),
  })
  const sig = alice.sign(payload)
  const signed = runtime.encodeSignedExtrinsic(callData, alice.publicKey, sig, alice.cryptoType, {
    era: '00',
    nonce: 3n,
    tip: 0n,
    metadataHashEnabled: false,
  })
  const signedHex = `0x${signed.bytes.toString('hex')}`
  const upperHex = `0X${signed.bytes.toString('hex').toUpperCase()}`

  const decodedBytes = runtime.decodeExtrinsic(signed.bytes)
  const decodedHex = runtime.decodeExtrinsic(signedHex)
  const decodedUpper = runtime.decode_extrinsic(upperHex)
  assert.deepEqual(decodedHex, decodedBytes)
  assert.deepEqual(decodedUpper, decodedBytes)
  assert.throws(() => runtime.decodeExtrinsic('not-hex'), TypeError)
  assert.throws(() => runtime.decodeExtrinsic('0x123'), TypeError)
  assert.throws(() => runtime.decodeExtrinsic('0x0x' + signed.bytes.toString('hex')), TypeError)
  assert.throws(() => runtime.decodeExtrinsic('0X0x' + signed.bytes.toString('hex')), TypeError)
  assert.throws(() => runtime.decodeExtrinsic('0x0X' + signed.bytes.toString('hex')), TypeError)
  assert.throws(() => runtime.decodeExtrinsic(''), TypeError)

  if (await ensureBrowserWasm()) {
    const wasmRuntime = new browser.Runtime(new Uint8Array(metadataBytes), 419, 1, 42)
    const browserDecoded = wasmRuntime.decodeExtrinsic(signedHex)
    assert.equal(browserDecoded.nonce, 3)
    assert.equal(browserDecoded.call.call_module, 'System')
    assert.throws(() => wasmRuntime.decodeExtrinsic('not-hex'), TypeError)
    assert.throws(() => wasmRuntime.decodeExtrinsic('0x0x' + signed.bytes.toString('hex')), TypeError)
    assert.throws(() => wasmRuntime.decodeExtrinsic('0X0x' + signed.bytes.toString('hex')), TypeError)
    assert.throws(() => wasmRuntime.decodeExtrinsic('0x0X' + signed.bytes.toString('hex')), TypeError)
  }
})

test('metagraph and identity fields decode byte arrays to UTF-8 strings', async () => {
  assert.deepEqual(utf8Text([true, false]), [true, false])
  assert.deepEqual(utf8Text([null]), [null])

  const rawGraph = {
    netuid: 1,
    name: [65, 112, 101, 120],
    symbol: [84, 65, 79],
    identity: {
      subnet_name: [65, 112, 101, 120],
      github_repo: Buffer.from('https://github.com/opentensor/apex'),
      subnet_contact: [],
      subnet_url: [104, 116, 116, 112, 115, 58, 47, 47, 97, 112, 101, 120],
      discord: [],
      description: [83, 117, 98, 110, 101, 116, 32, 49],
      logo_url: [],
      additional: [],
    },
    block: 100,
    tempo: 360,
    hotkeys: [alice.ss58Address, bob.ss58Address],
    coldkeys: [alice.ss58Address, bob.ss58Address],
    identities: [
      {
        name: [65, 108, 105, 99, 101],
        url: [104, 116, 116, 112, 115, 58, 47, 47, 97, 46, 116, 101, 115, 116],
        github_repo: [],
        image: [],
        discord: [],
        description: [86, 97, 108],
        additional: [],
      },
      null,
    ],
    rank: [1, 2],
    emission: [10n, 20n],
    tao_stake: [5n, 6n],
    alpha_in: 10n,
    tao_in: 20n,
    axons: [{ ip: 0n, ip_type: 4, port: 0 }, { ip: 0n, ip_type: 4, port: 0 }],
  }

  const view = {
    block: 100,
    at: async () => view,
    query: async () => null,
    queryMap: async () => [],
    queryBatch: async () => [],
    runtime: async () => rawGraph,
    constant: async () => 0n,
    balance: (rao, netuid = 0) => Balance.fromRao(rao, netuid),
    blockTime: async () => 12,
  }

  const readGraph = await dispatchRead(view, 'metagraph', { netuid: 1 })
  assert.equal(readGraph.name, 'Apex')
  assert.equal(readGraph.symbol, 'TAO')
  assert.equal(readGraph.identity.subnet_name, 'Apex')
  assert.equal(readGraph.identity.github_repo, 'https://github.com/opentensor/apex')
  assert.equal(readGraph.identities[0].name, 'Alice')
  assert.equal(readGraph.identities[0].url, 'https://a.test')
  assert.equal(readGraph.identities[1], null)

  const metagraph = await fetchMetagraph(view, 1, { commitments: false })
  assert.equal(metagraph.name, 'Apex')
  assert.equal(metagraph.symbol, 'TAO')
  assert.equal(metagraph.identity.subnet_name, 'Apex')
  assert.equal(metagraph.neuron(0).identity.name, 'Alice')
  assert.equal(metagraph.neuron(1).identity, null)

  const client = new sdk.BrowserChainClient('local', { endpoint: 'http://127.0.0.1:9944' })
  client.runtime = async () => rawGraph
  const clientGraph = await client.metagraph(1)
  assert.equal(clientGraph.name, 'Apex')
  assert.equal(clientGraph.identity.subnet_name, 'Apex')
  assert.equal(clientGraph.identities[0].name, 'Alice')
})

test('quote results and lending plan previews include machine-readable rao bigint fields alongside display fields', async () => {
  const view = {
    block: 200,
    at: async () => view,
    query: async () => null,
    queryMap: async () => [],
    queryBatch: async () => [],
    constant: async () => 0n,
    balance: (rao, netuid = 0) => Balance.fromRao(rao, netuid),
    runtime: async (item) => {
      switch (`${item[0]}.${item[1]}`) {
        case 'LendingRuntimeApi.quote_open_short':
          return { Ok: { proceeds: 2_000_000_000n, notional: 2_000_000_000n, cover: 2_500_000_000n, min_collateral: 14_618_945_040n } }
        case 'LendingRuntimeApi.quote_close_short':
          return { Ok: { interest: 10_000_000n, cost: 1_000_000_000n, refund: 400_000_000n } }
        case 'LendingRuntimeApi.quote_open_long':
          return { Ok: { lifted_alpha: 1_000_000_000n, required_alpha: 2_000_000_000n } }
        case 'LendingRuntimeApi.quote_close_long':
          return { Ok: { interest_burned: 10_000_000n, alpha_sold: 100_000_000n, lifted_tao: 1_000_000_000n, lifted_alpha: 1_000_000_000n, collateral_returned: 900_000_000n } }
        case 'LendingRuntimeApi.quote_open_buy_long':
          return { Ok: { lifted_alpha: 1_000_000_000n, required_alpha: 2_000_000_000n, alpha_bought: 800_000_000n } }
        case 'LendingRuntimeApi.quote_close_buy_long':
          return { Ok: { interest_burned: 10_000_000n, interest_alpha_sold: 50_000_000n, lifted_tao: 1_000_000_000n, alpha_sold: 500_000_000n, lifted_alpha: 1_000_000_000n, collateral_returned: 900_000_000n } }
        case 'SwapRuntimeApi.sim_swap_tao_for_alpha':
          return { tao_amount: 1_000_000_000n, alpha_amount: 2_000_000_000n, tao_fee: 1_000_000n, alpha_fee: 2_000_000n, tao_slippage: 3_000_000n, alpha_slippage: 4_000_000n }
        case 'GammaRuntimeApi.sim_mint_gamma':
          return { Ok: [5_000_000_000n, 2_500_000_000n, 10_000_000_000n] }
        default:
          return null
      }
    },
  }

  const openShortQuote = await dispatchRead(view, 'quote_open_short', { netuid: 3, amount_alpha: '2' })
  assert.equal(openShortQuote.min_collateral_tao.toString(), '14.61894504 TAO')
  assert.equal(openShortQuote.min_collateral_rao, 14_618_945_040n)
  assert.equal(openShortQuote.proceeds_rao, 2_000_000_000n)
  assert.equal(openShortQuote.notional_rao, 2_000_000_000n)
  assert.equal(openShortQuote.cover_rao, 2_500_000_000n)
  assert.equal(openShortQuote.amount_rao, 2_000_000_000n)
  assert.equal(Object.prototype.propertyIsEnumerable.call(openShortQuote, 'toJSON'), false)
  const openShortJson = JSON.parse(JSON.stringify(openShortQuote))
  assert.equal(openShortJson.min_collateral_rao, '14618945040')
  assert.equal(openShortJson.proceeds_rao, '2000000000')

  const closeShortQuote = await dispatchRead(view, 'quote_close_short', { netuid: 3, coldkey_ss58: alice.ss58Address })
  assert.equal(closeShortQuote.interest_rao, 10_000_000n)
  assert.equal(closeShortQuote.buyback_cost_rao, 1_000_000_000n)
  assert.equal(closeShortQuote.refund_rao, 400_000_000n)
  assert.equal(JSON.parse(JSON.stringify(closeShortQuote)).refund_rao, '400000000')

  const stakeQuote = await dispatchRead(view, 'quote_stake', { netuid: 3, amount_tao: '1' })
  assert.equal(stakeQuote.tao_rao, 1_000_000_000n)
  assert.equal(stakeQuote.alpha_rao, 2_000_000_000n)
  assert.equal(stakeQuote.tao_fee_rao, 1_000_000n)
  assert.equal(stakeQuote.alpha_fee_rao, 2_000_000n)
  assert.equal(JSON.parse(JSON.stringify(stakeQuote)).alpha_rao, '2000000000')

  const gammaQuote = await dispatchRead(view, 'quote_mint_gamma', { netuid: 3, amount_tao: '1' })
  assert.equal(gammaQuote.alpha_burned_rao, 5_000_000_000n)
  assert.equal(gammaQuote.tao_value_rao, 2_500_000_000n)
  assert.equal(JSON.parse(JSON.stringify(gammaQuote)).alpha_burned_rao, '5000000000')

  const reader = {
    blockHash: async () => '0x' + '11'.repeat(32),
    query: async (_p, item) => item === 'Account' ? { data: { free: 20_000_000_000n } } : null,
    runtimeCall: async (_api, method) => {
      if (method === 'quote_open_short') {
        return { Ok: { proceeds: 2_000_000_000n, cover: 2_500_000_000n, min_collateral: 14_618_945_040n } }
      }
      if (method === 'market') return { base_rate_bps: 500n, long_base_rate_bps: 650n }
      return null
    },
  }
  const plan = await buildIntent('open_short', { netuid: 3, alpha: '2' }).prepare(reader, { coldkey: alice.ss58Address })
  assert.equal(plan.preview.min_collateral_tao, '14.61894504')
  assert.equal(plan.preview.min_collateral_rao, 14_618_945_040n)
  assert.equal(plan.preview.proceeds_rao, 2_000_000_000n)
  assert.equal(plan.preview.cover_rao, 2_500_000_000n)
  assert.equal(typeof plan.preview.collateral_rao, 'bigint')
  assert.equal(typeof plan.preview.min_tao_out_rao, 'bigint')
  const previewJson = JSON.parse(JSON.stringify(plan.preview))
  assert.equal(previewJson.min_collateral_rao, '14618945040')
  assert.equal(previewJson.proceeds_rao, '2000000000')
})

test('quoteOpenShort and open_short accept consistent alpha/amount_alpha and positional/object args', async () => {
  const seenParams = []
  const view = {
    block: 200,
    at: async () => view,
    query: async () => null,
    queryMap: async () => [],
    queryBatch: async () => [],
    constant: async () => 0n,
    balance: (rao, netuid = 0) => Balance.fromRao(rao, netuid),
    runtime: async (item, params) => {
      seenParams.push([item, params])
      if (item[1] === 'quote_open_short') {
        return { Ok: { proceeds: 2_000_000_000n, notional: 2_000_000_000n, cover: 2_500_000_000n, min_collateral: 500_000_000n } }
      }
      return null
    },
  }

  const lendingNs = bindReadNamespace({}, 'Lending', async () => view)
  const accountsNs = bindReadNamespace({}, 'Accounts & keys', async () => view)

  const qPos = await lendingNs.quoteOpenShort(3, '2')
  const qObjAmount = await lendingNs.quoteOpenShort({ netuid: 3, amount_alpha: '2' })
  const qObjAlpha = await lendingNs.quoteOpenShort({ netuid: 3, alpha: '2' })
  const qSnakeAlpha = await lendingNs.quote_open_short({ netuid: 3, alpha: '2' })
  const qDispatchAlpha = await dispatchRead(view, 'quote_open_short', { netuid: 3, alpha: '2' })
  assert.equal(qPos.min_collateral_rao, 500_000_000n)
  assert.equal(qObjAmount.min_collateral_rao, 500_000_000n)
  assert.equal(qObjAlpha.min_collateral_rao, 500_000_000n)
  assert.equal(qSnakeAlpha.min_collateral_rao, 500_000_000n)
  assert.equal(qDispatchAlpha.min_collateral_rao, 500_000_000n)
  await assert.rejects(
    () => dispatchRead(view, 'quote_open_short', { netuid: 3, alpha: '2', amount_alpha: '2' }),
    /not both/i,
  )

  // Keypair positional address objects still work through bindReadNamespace.
  const bal = await accountsNs.balance(alice)
  assert.equal(bal.rao, 0n)

  const intentAlpha = buildIntent('open_short', { netuid: 3, alpha: '2' })
  const intentAmountAlpha = buildIntent('open_short', { netuid: 3, amount_alpha: '2' })
  assert.deepEqual(intentAmountAlpha.toJSON(), intentAlpha.toJSON())
  assert.deepEqual(intentFromJSON({ op: 'open_short', netuid: 3, amount_alpha: '2' }).toJSON(), intentAlpha.toJSON())
  assert.throws(() => buildIntent('open_short', { netuid: 3, alpha: '2', amount_alpha: '2' }), /not both/i)

  const rootAlpha = buildIntent('open_short_with_root_stake', { netuid: 3, hotkey_ss58: alice.ss58Address, alpha: '2' })
  const rootAmountAlpha = buildIntent('open_short_with_root_stake', { netuid: 3, hotkey_ss58: alice.ss58Address, amount_alpha: '2' })
  assert.deepEqual(rootAmountAlpha.toJSON(), rootAlpha.toJSON())
})

test('concurrent namespace quotes snapshot and freeze arguments across awaits', async () => {
  const delayedView = {
    block: 200,
    at: async () => delayedView,
    query: async () => null,
    queryMap: async () => [],
    queryBatch: async () => [],
    constant: async () => 0n,
    balance: (rao, netuid = 0) => Balance.fromRao(rao, netuid),
    runtime: async (_item, params) => {
      const netuid = params[0]
      return {
        Ok: {
          proceeds: BigInt(netuid) * 1_000_000_000n,
          notional: BigInt(netuid) * 1_000_000_000n,
          cover: BigInt(netuid) * 2_000_000_000n,
          min_collateral: BigInt(netuid) * 500_000_000n,
        },
      }
    },
  }
  const lendingNs = bindReadNamespace({}, 'Lending', async () => {
    await new Promise(resolve => setTimeout(resolve, 10))
    return delayedView
  })

  const sharedParams = { netuid: 1, alpha: '2' }
  const firstPromise = lendingNs.quoteOpenShort(sharedParams)
  sharedParams.netuid = 9
  const secondPromise = lendingNs.quoteOpenShort(sharedParams)
  const [first, second] = await Promise.all([firstPromise, secondPromise])

  assert.equal(first.netuid, 1)
  assert.equal(first.min_collateral_rao, 500_000_000n)
  assert.equal(second.netuid, 9)
  assert.equal(second.min_collateral_rao, 4_500_000_000n)

  const delayedDispatchView = {
    at: async () => {
      await new Promise(resolve => setTimeout(resolve, 10))
      return delayedView
    },
  }
  const directParams = { netuid: 2, alpha: '2' }
  const directFirstPromise = dispatchRead(delayedDispatchView, 'quote_open_short', directParams)
  directParams.netuid = 8
  const directSecondPromise = dispatchRead(delayedDispatchView, 'quote_open_short', directParams)
  const [directFirst, directSecond] = await Promise.all([directFirstPromise, directSecondPromise])
  assert.equal(directFirst.netuid, 2)
  assert.equal(directFirst.min_collateral_rao, 1_000_000_000n)
  assert.equal(directSecond.netuid, 8)
  assert.equal(directSecond.min_collateral_rao, 4_000_000_000n)
})

test('generated namespace types omit named-params overloads for hand-written Node methods', () => {
  const dts = fs.readFileSync(path.join(__dirname, '../src/read-namespaces.ts'), 'utf8')
  for (const method of [
    'burn', 'commit_reveal_enabled', 'commitRevealEnabled', 'metagraph',
    'subnet', 'subnet_hyperparameters', 'subnetHyperparameters',
    'stake', 'stake_for_coldkey', 'stakeForColdkey',
  ]) {
    assert.equal(new RegExp(`^\\s+${method}\\(params: ReadParams`, 'm').test(dts), false, `${method} should not advertise named params`)
  }
  assert.match(dts, /^\s+quoteOpenShort\(params: ReadParams\['quote_open_short'\]/m)
})

test('README build instructions and catalog counts match the repository', () => {
  const readme = fs.readFileSync(path.join(__dirname, '../README.md'), 'utf8')
  const readsCount = listReads().length
  const intentsCount = listIntentTools().length
  assert.match(readme, new RegExp('`listReads\\(\\)`\\s+describes\\s+all\\s+' + readsCount + '\\s+registered\\s+reads'))
  assert.match(readme, new RegExp('`listIntentTools\\(\\)`\\s+describes\\s+all\\s+' + intentsCount + '\\s+semantic\\s+operations'))
  assert.match(readme, /wasm-pack`? `0\.13\.1`/)
  assert.match(readme, /rust-toolchain\.toml/)
  assert.match(readme, /Node\.js `>= 22`/)
})
