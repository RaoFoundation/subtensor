'use strict'
const test = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')

const sdk = require('../dist')
const { Balance } = require('../dist/balance')
const { buildIntent, checkIntentPolicy } = require('../dist/intents')
const { dispatchRead } = require('../dist/reads')
const { bigintRatio, raoToNumber } = require('../dist/reads/base')
const { decodeCommitmentFields, Metagraph } = require('../dist/metagraph')
const { CUSTOM_TRANSACTION_ERRORS, DISPATCH_ERROR_CODES } = require('../dist/error-catalog')
const { inspectRawCallShielding, validateRawRegistrationCall } = require('../dist/shield-carrier')
const golden = require('../../python/tests/fixtures/golden.json')

const alice = sdk.Keypair.fromUri('//Alice')
const bob = sdk.Keypair.fromUri('//Bob')
const metadata = sdk.decodeOptionalOpaqueMetadata(Buffer.from(golden.metadata.v15_hex.slice(2), 'hex'))
const runtime = new sdk.Runtime(metadata, 419, 1, 42)

test('Finding #2: services reject private/loopback/link-local/obfuscated/DNS-private on-chain URLs even on local client', async () => {
  const forbiddenUrls = [
    'http://127.0.0.1:8080/doc.json',
    'https://127.0.0.1/doc.json',
    'https://10.0.0.1/doc.json',
    'https://172.16.0.1/doc.json',
    'https://192.168.1.1/doc.json',
    'https://169.254.169.254/latest/meta-data',
    'https://100.64.0.1/doc.json',
    'https://[::1]/doc.json',
    'https://[::ffff:127.0.0.1]/doc.json',
    'https://[::ffff:7f00:1]/doc.json',
    'https://[fc00::1]/doc.json',
    'https://[fe80::1]/doc.json',
    'https://2130706433/doc.json',
    'https://0177.0.0.1/doc.json',
    'https://0x7f000001/doc.json',
    'https://localhost./doc.json',
    'https://service.internal/doc.json',
  ]
  const neverFetch = async url => { throw new Error(`SSRF fetch should never run for ${url}`) }
  for (const url of forbiddenUrls) {
    const client = {
      network: 'local',
      endpoint: 'ws://127.0.0.1:9944',
      at: async () => ({
        read: async () => ({ [bob.ss58Address]: { url, owner: true } }),
        queryMap: async () => [[[1, bob.ss58Address], { url }]],
      }),
    }
    await assert.rejects(sdk.services.load(client, 1, bob.ss58Address, { fetch: neverFetch }), /must use (https|a public host)/, url)
    await assert.rejects(sdk.services.loadDocument(client, 1, bob.ss58Address, { fetch: neverFetch }), /must use (https|a public host)/, url)
    const discovered = await sdk.services.discover(client, { netuid: 1, fetch: neverFetch })
    assert.equal(discovered[0].service, null, url)
    assert.match(discovered[0].problem, /must use (https|a public host)/, url)
  }

  // DNS resolution returning a private IP is rejected before fetching.
  const dnsClient = {
    network: 'local',
    at: async () => ({
      read: async () => ({ [bob.ss58Address]: { url: 'https://rebind.example.com/doc.json', owner: true } }),
      queryMap: async () => [],
    }),
  }
  await assert.rejects(
    sdk.services.load(dnsClient, 1, bob.ss58Address, {
      fetch: neverFetch,
      lookup: async () => ['127.0.0.1'],
    }),
    /resolves to a non-public host/,
  )
  await assert.rejects(
    sdk.services.load(dnsClient, 1, bob.ss58Address, {
      fetch: neverFetch,
      lookup: async () => ['::ffff:10.0.0.5'],
    }),
    /resolves to a non-public host/,
  )
})

test('Finding #20: services encode multipart/form-data properly and enforce maxBytes while streaming', async () => {
  const doc = {
    name: 'Upload Service',
    description: 'multipart test',
    publishers: [{ netuid: 1, hotkey: bob.ss58Address }],
    services: [{ type: 'openapi', spec: 'https://api.example.com/openapi.json' }],
    payments: [{ type: 'gamma', signature: 'btauth/1', balance: 'https://api.example.com/balance' }],
  }
  const spec = {
    openapi: '3.0.3',
    info: { title: 'Upload', version: '1.0' },
    servers: [{ url: 'https://api.example.com' }],
    paths: {
      '/upload': {
        post: {
          operationId: 'upload_file',
          security: [],
          requestBody: {
            required: true,
            content: {
              'multipart/form-data': {
                schema: {
                  type: 'object',
                  required: ['label', 'file'],
                  properties: {
                    label: { type: 'string' },
                    file: { type: 'string', format: 'binary' },
                  },
                },
              },
            },
          },
          responses: { '200': { description: 'ok' } },
        },
      },
    },
  }
  const seen = []
  const fakeFetch = async (url, init) => {
    seen.push({ url, init })
    if (url.endsWith('/doc.json')) return { status: 200, headers: { 'content-type': 'application/json' }, url, arrayBuffer: async () => Buffer.from(JSON.stringify(doc)) }
    if (url.endsWith('/openapi.json')) return { status: 200, headers: { 'content-type': 'application/json' }, url, arrayBuffer: async () => Buffer.from(JSON.stringify(spec)) }
    return { status: 200, headers: { 'content-type': 'application/json' }, url, arrayBuffer: async () => Buffer.from('{"ok":true}') }
  }
  const svc = await sdk.services.loadUrl('https://api.example.com/doc.json', { fetch: fakeFetch })
  const payload = new Uint8Array([0x89, 0x50, 0x4e, 0x47])
  await svc.call('upload_file', { label: 'avatar', file: payload }, { fetch: fakeFetch })
  const req = seen.at(-1).init
  assert.match(req.headers['Content-Type'], /^multipart\/form-data; boundary=----bittensor-[0-9a-f]+$/)
  const text = Buffer.from(req.body).toString('latin1')
  assert.match(text, /Content-Disposition: form-data; name="label"\r\n\r\navatar\r\n/)
  assert.match(text, /Content-Disposition: form-data; name="file"; filename="file"\r\nContent-Type: application\/octet-stream\r\n\r\n\x89PNG\r\n/)

  // Streaming response exceeding MAX_SERVICE_DOCUMENT_BYTES stops pulling chunks immediately.
  let pulled = 0
  let cancelled = false
  const hugeStream = new ReadableStream({
    pull(controller) {
      pulled += 1
      controller.enqueue(new Uint8Array(2 * 1024 * 1024))
    },
    cancel() { cancelled = true },
  }, new CountQueuingStrategy({ highWaterMark: 0 }))
  await assert.rejects(
    sdk.services.loadUrl('https://api.example.com/huge.json', {
      fetch: async url => ({
        status: 200,
        headers: { 'content-type': 'application/json' },
        url,
        body: hugeStream,
        arrayBuffer: async () => { throw new Error('must stream, not call arrayBuffer') },
      }),
    }),
    err => err.code === 'limit_exceeded',
  )
  assert.equal(cancelled, true)
  assert.ok(pulled <= 5, `expected early abort after <= 5 chunks, pulled ${pulled}`)
})

test('Finding #3: Client.submit and BrowserChainClient.submit enforce descriptor_shielding and decode nested hex calls', async () => {
  const addCollateral = { pallet: 'SubtensorModule', call: 'add_collateral', params: { netuid: 1, hotkey: bob.ss58Address, alpha: 100n, limit_price: 200n } }
  const registerLimit = { pallet: 'SubtensorModule', call: 'register_limit', params: { netuid: 1, hotkey: bob.ss58Address, limit_price: 100n } }

  // Nested hex call inside Utility.batch_all is decoded and inspected.
  const encodedTransfer = runtime.composeCall('Balances', 'transfer_keep_alive', { dest: bob.ss58Address, value: 1n })
  const encodedBurnedReg = runtime.composeCall('SubtensorModule', 'burned_register', { netuid: 1, hotkey: bob.ss58Address })
  const decodeCall = bytes => runtime.decodeCall(bytes)
  assert.equal(
    inspectRawCallShielding({ pallet: 'Utility', call: 'batch_all', params: { calls: ['0x' + encodedTransfer.toString('hex')] } }, {}, decodeCall).requiresShield,
    false,
  )
  assert.throws(
    () => validateRawRegistrationCall({ pallet: 'Utility', call: 'batch_all', params: { calls: ['0x' + encodedBurnedReg.toString('hex')] } }, decodeCall),
    /register_limit/,
  )
  assert.throws(
    () => validateRawRegistrationCall({ pallet: 'Crowdloan', call: 'create', params: { call: '0x0102' } }),
    /opaque nested call/,
  )

  // Client.submit rejects add_collateral with mevShield: false and routes default through submitRawShielded.
  const nodeClient = new sdk.Client('local')
  nodeClient.runtimeAt = async () => runtime
  let shieldedCalled = false
  nodeClient.submitRawShielded = async () => { shieldedCalled = true; return { status: 'submitted', message: 'ok', events: [], extrinsicHash: '0x01' } }
  await assert.rejects(nodeClient.submit(addCollateral, alice, { allowRawCall: true, mevShield: false }), /MEV shielding/)
  await nodeClient.submit(addCollateral, alice, { allowRawCall: true })
  assert.equal(shieldedCalled, true)
  await nodeClient.close()

  // BrowserChainClient.submit also rejects add_collateral/register_limit without shielding and rejects uncapped burned_register.
  const browserClient = new sdk.BrowserChainClient('local')
  browserClient.runtimeAt = async () => runtime
  let browserShieldedCalled = false
  browserClient.submitBrowserRawShielded = async () => { browserShieldedCalled = true; return { status: 'submitted', message: 'ok', events: [], extrinsicHash: '0x02' } }
  await assert.rejects(browserClient.submit(addCollateral, alice, { allowRawCall: true, mevShield: false, nonce: 0 }), /MEV shielding/)
  await assert.rejects(browserClient.submit(registerLimit, alice, { allowRawCall: true, mevShield: false, nonce: 0 }), /MEV shielding/)
  await assert.rejects(browserClient.submit({ pallet: 'SubtensorModule', call: 'burned_register', params: { netuid: 1, hotkey: bob.ss58Address } }, alice, { allowRawCall: true, nonce: 0 }), /register_limit/)
  await browserClient.submit(addCollateral, alice, { allowRawCall: true, nonce: 0 })
  assert.equal(browserShieldedCalled, true)
  await browserClient.close()
})

test('Finding #4: open_long, open_buy_long, and spend_gamma carry unbounded spend and are blocked by maxSpendRao: 0n', async () => {
  const zeroCap = { maxSpendRao: 0n }
  const reader = {
    blockHash: async () => '0x' + '11'.repeat(32),
    decodeAddress: sdk.publicKeyFromSs58,
    query: async (_p, item) => item === 'Services' ? { url: 'https://example.com' } : { data: { free: 10_000_000_000n } },
    runtimeCall: async (_api, method) => {
      if (method === 'get_stake_info_for_hotkey_coldkey_netuid') return { stake: 5_000_000_000n }
      if (method === 'market') return { base_rate_bps: 500n, long_base_rate_bps: 650n, long_cap_room: 10_000_000_000n }
      if (method === 'quote_open_long' || method === 'quote_open_buy_long') return { Ok: { lifted_alpha: 1_000_000_000n, required_alpha: 1_500_000_000n, alpha_bought: 1_000_000_000n } }
      if (method === 'get_gamma_deposit') return { deposit: { coldkey: alice.ss58Address, balance: 5_000_000_000n, daily_spend_cap: null }, spendable: 5_000_000_000n }
      return null
    },
  }
  const ctx = { coldkey: alice.ss58Address, hotkey: bob.ss58Address }
  for (const intent of [
    buildIntent('open_long', { netuid: 1, hotkey_ss58: bob.ss58Address, tao: '1' }),
    buildIntent('open_buy_long', { netuid: 1, hotkey_ss58: bob.ss58Address, alpha: '2' }),
    buildIntent('spend_gamma', { netuid: 1, service_hotkey_ss58: bob.ss58Address, amount_gamma: '1' }),
  ]) {
    const plan = await intent.prepare(reader, ctx)
    assert.equal(plan.spendRao, 'unbounded', `${intent.op} plan must carry unbounded spend`)
    const violations = checkIntentPolicy(plan, zeroCap)
    assert.ok(violations.length > 0, `${intent.op} must fail maxSpendRao: 0n`)
  }
  const metaMint = sdk.evaluatePolicy('transaction.intent_metadata', { op: 'mint_gamma', args: { amount_tao: '5000000000' } })
  assert.equal(metaMint.spend_rao, '5000000000')
  assert.equal(sdk.evaluatePolicy('transaction.intent_metadata', { op: 'open_long', args: {} }).spend_rao, 'unbounded')
  assert.equal(sdk.evaluatePolicy('transaction.intent_metadata', { op: 'spend_gamma', args: {} }).spend_rao, 'unbounded')
})

test('Finding #5: BrowserChainClient.query returns undefined for absent OptionQuery instead of decoding 0x00 default', async () => {
  const client = new sdk.BrowserChainClient('local')
  client.resolveReadBlockHash = async () => '0x' + '11'.repeat(32)
  client.runtimeAt = async () => ({
    storageKey: () => Buffer.from([1, 2]),
    storageEntry: (_p, item) => item === 'OptionalItem'
      ? { valueType: 'u8', modifier: 'Optional', defaultBytes: Buffer.from([0]) }
      : item === 'UnitItem'
        ? { valueType: '()', modifier: 'Optional', defaultBytes: Buffer.from([0]) }
        : { valueType: 'u8', modifier: 'Default', defaultBytes: Buffer.from([7]) },
    decode: (ty, bytes) => ty === '()' ? [] : bytes[0],
  })
  client.rpc = async (_m, [key]) => key === '0x0102' ? null : '0x'
  assert.equal(await client.query('SubtensorModule', 'OptionalItem', []), undefined)
  assert.equal(await client.query('SubtensorModule', 'DefaultItem', []), 7)
  client.rpc = async () => '0x'
  assert.deepEqual(await client.query('SubtensorModule', 'UnitItem', []), [])
  await client.close()
})

test('Finding #6: decodeCommitmentFields decodes BigRaw payloads (>128 bytes) for UTF-8, 0x-text, and binary', () => {
  const text129 = 'x'.repeat(129)
  const text512 = 'z'.repeat(512)
  assert.equal(decodeCommitmentFields([{ BigRaw: text129 }]), text129)
  assert.equal(decodeCommitmentFields([{ BigRaw: text512 }]), text512)
  const literal0x = '0x' + '61'.repeat(100)
  assert.equal(decodeCommitmentFields([{ BigRaw: '0x' + Buffer.from(literal0x, 'utf8').toString('hex') }]), literal0x)
  const binaryHex = '0x' + 'fffe'.repeat(70)
  assert.equal(decodeCommitmentFields([{ BigRaw: binaryHex }]), binaryHex)
  assert.equal(decodeCommitmentFields([{ BigRaw: new TextEncoder().encode(text129) }]), text129)
  assert.equal(decodeCommitmentFields(['None', { TimelockRevealFailed: { reveal_round: 1 } }, { Sha256: '0x' + 'aa'.repeat(32) }]), 'sha256:0x' + 'aa'.repeat(32))
})

test('Findings #7, #8, #9, #13: snapshot metagraph block forwarding, subnet_hyperparameters map, archive fallback, staking address normalization', async () => {
  const client = new sdk.Client('local', { archiveEndpoints: ['wss://archive.example.invalid'] })
  const seenBlocks = []
  const seenStakeArgs = []
  client.resolveReadBlockHash = async b => typeof b === 'string' ? b : b != null ? '0x' + String(b).padStart(64, '0') : '0x' + 'aa'.repeat(32)
  client.requireNativeClient = async () => ({
    metagraph: async (_netuid, blockHash) => {
      seenBlocks.push(blockHash)
      if (blockHash === '0x' + '00'.repeat(31) + '99') throw new Error('State already discarded for 0x99')
      return { ok: true, blockHash }
    },
    subnetHyperparameters: async (_netuid, blockHash) => {
      if (blockHash === '0x' + '00'.repeat(31) + '99') throw new Error('State already discarded for 0x99')
      return [{ name: 'tempo', valueType: 'U16', value: 360 }]
    },
    neurons: async (_netuid, blockHash) => {
      if (blockHash === '0x' + '00'.repeat(31) + '99') throw new Error('State already discarded for 0x99')
      return [{ uid: 0 }]
    },
    stakeRao: async (coldkey, hotkey, _netuid, blockHash) => {
      seenStakeArgs.push([coldkey, hotkey])
      if (blockHash === '0x' + '00'.repeat(31) + '99') throw new Error('State already discarded for 0x99')
      return 1_500_000_000n
    },
  })
  const archiveCalls = []
  client.archiveRuntimeCall = async (api, params, blockHash) => {
    archiveCalls.push([api, params, blockHash])
    if (api[1] === 'get_metagraph') return { archived: true }
    if (api[1] === 'get_subnet_hyperparams_v3') return [{ name: 'tempo', value: { U16: 360 } }]
    if (api[1] === 'get_neurons_lite') return [{ uid: 0, archived: true }]
    if (api[1] === 'get_stake_info_for_hotkey_coldkey_netuid') return { stake: 2_000_000_000n }
    return null
  }
  client.blockNumber = async () => 10
  client.blockHash = async () => '0x' + 'aa'.repeat(32)
  client.runtime = async (api) => api[1] === 'get_subnet_hyperparams_v3' ? [{ name: 'tempo', value: { U16: 360 } }] : null
  client.at = async () => ({
    block: 10,
    at: async function () { return this },
    runtime: async (api) => api[1] === 'get_subnet_hyperparams_v3' ? [{ name: 'tempo', value: { U16: 360 } }] : null,
  })

  // Finding #7: snapshot.subnets.metagraph forwards explicit block override.
  const snap = new sdk.Snapshot(client, 10, '0x' + 'bb'.repeat(32))
  await snap.subnets.metagraph(1)
  await snap.subnets.metagraph(1, '0x' + 'cc'.repeat(32))
  assert.deepEqual(seenBlocks, ['0x' + 'bb'.repeat(32), '0x' + 'cc'.repeat(32)])

  // Finding #8: subnet_hyperparameters / subnetHyperparameters return flat name->value map; hyperparameters stays array.
  const mapA = await client.subnets.subnet_hyperparameters(1)
  const mapB = await client.subnets.subnetHyperparameters(1)
  assert.deepEqual(mapA, { tempo: 360 })
  assert.deepEqual(mapB, { tempo: 360 })
  assert.ok(Array.isArray(await client.subnets.hyperparameters(1)))

  // Finding #9: pruned state triggers archive fallback on metagraph, hyperparameters, neurons.all, and staking.get.
  const prunedHash = '0x' + '00'.repeat(31) + '99'
  assert.deepEqual(await client.subnets.metagraph(1, prunedHash), { archived: true })
  assert.deepEqual(await client.subnets.hyperparameters(1, prunedHash), [{ name: 'tempo', valueType: 'U16', value: 360 }])
  assert.deepEqual(await client.neurons.all(1, true, prunedHash), [{ uid: 0, archived: true }])
  assert.equal((await client.staking.get(alice.ss58Address, bob.ss58Address, 1, prunedHash)).rao, 2_000_000_000n)
  assert.equal(archiveCalls.length, 4)

  // Finding #13: staking.stake() normalizes Keypair and address objects to SS58 strings.
  seenStakeArgs.length = 0
  const bal1 = await client.staking.stake(alice, bob, 1)
  const bal2 = await client.staking.get({ ss58Address: alice.ss58Address }, { address: bob.ss58Address }, 1)
  assert.equal(bal1.rao, 1_500_000_000n)
  assert.equal(bal2.rao, 1_500_000_000n)
  assert.deepEqual(seenStakeArgs, [
    [alice.ss58Address, bob.ss58Address],
    [alice.ss58Address, bob.ss58Address],
  ])
  await client.close()
})

test('Finding #11: BrowserChainClient computes and passes feeRao to maxFeeRao policy', async () => {
  const client = new sdk.BrowserChainClient('local')
  client.blockHash = async () => '0x' + '11'.repeat(32)
  client.blockNumber = async () => 50
  client.genesisHash = async () => '0x' + '22'.repeat(32)
  client.runtimeAt = async () => runtime
  client.rpc = async method => {
    if (method === 'payment_queryInfo') return { partialFee: '500' }
    if (method === 'system_properties') return { tokenSymbol: 'TAO', tokenDecimals: 9, ss58Format: 42 }
    if (method === 'state_getRuntimeVersion') return { specVersion: 419, transactionVersion: 1, specName: 'node-subtensor' }
    throw new Error(`unexpected rpc ${method}`)
  }
  const intent = sdk.IntentCall.transfer(bob.ss58Address, 1_000_000_000n)
  const signed = await client.signExtrinsic(intent, alice, { nonce: 0, policy: { maxFeeRao: 1000n } })
  assert.ok(signed.bytes.length > 0)
  await assert.rejects(
    client.signExtrinsic(intent, alice, { nonce: 0, policy: { maxFeeRao: 400n } }),
    /rejected by policy.*500.*400/,
  )
  await client.close()
})

test('Finding #12: Balance.fromTao handles scientific notation exactly and still rejects >9 decimals', () => {
  assert.equal(Balance.fromTao(0.000000001).rao, 1n)
  assert.equal(Balance.fromTao(1e-7).rao, 100n)
  assert.equal(Balance.fromTao(-0.000000001).rao, -1n)
  assert.equal(Balance.fromTao('1e-9').rao, 1n)
  assert.equal(Balance.fromTao(1e21).rao, 10n ** 30n)
  assert.throws(() => Balance.fromTao(1e-10), /9 decimal places/)
})

test('Findings #14, #15, #18, #24, #26: channel 0x reveal, commitments revealed_encoding, EVM errors 220/221, mechid, null identity, bigint-safe ratios', async () => {
  // Finding #14 & #15
  const queried = []
  const view = {
    block: 500,
    at: async () => view,
    hasStorage: async () => true,
    blockTime: async () => 12,
    balance: (rao, netuid = 0) => Balance.fromRao(rao, netuid),
    query: async (item, params) => {
      queried.push([item, params])
      if (item[1] === 'ChannelCommitmentOf') return { block: 10, deposit: 0n, info: { fields: [] } }
      if (item[1] === 'ChannelRevealedCommitments') return [['0x' + Buffer.from('0x6869', 'utf8').toString('hex'), 12], ['0xfffe', 13]]
      if (item[1] === 'LastUpdate') return [420, 480]
      return null
    },
    queryMap: async (item) => {
      if (item[1] === 'RevealedCommitments') return [[bob.ss58Address, [[Buffer.from([0x08, 0x68, 0x69]), 15]]]]
      return []
    },
  }
  const ch = await dispatchRead(view, 'channel_commitment', { netuid: 1, mechid: 0, channel: 0, hotkey_ss58: bob.ss58Address })
  assert.deepEqual(ch.revealed, [{ data: '0x6869', block: 12 }, { data: '0xfffe', block: 13 }])
  const scaleCommits = await dispatchRead(view, 'commitments', { netuid: 1, revealed_encoding: 'scale' })
  assert.equal(scaleCommits[0].commitment, 'hi')

  // Finding #18
  assert.equal(CUSTOM_TRANSACTION_ERRORS['220'], 'PqAuthorizationRequired')
  assert.equal(CUSTOM_TRANSACTION_ERRORS['221'], 'EcFreezeRejected')
  assert.equal(DISPATCH_ERROR_CODES.PqAuthorizationRequired, 'not_authorized')
  assert.equal(DISPATCH_ERROR_CODES.EcFreezeRejected, 'disabled')

  // Finding #24: blocks_since_last_update honors mechid and null identity encodes empty bytes.
  const delta = await dispatchRead(view, 'blocks_since_last_update', { netuid: 5, uid: 1, mechid: 2 })
  assert.equal(delta, 20)
  assert.deepEqual(queried.at(-1)[1], [2 * 4096 + 5])
  const idPlan = await buildIntent('set_identity', { name: 'Alice', url: null }).prepare({ query: async () => null }, { coldkey: alice.ss58Address })
  assert.deepEqual(idPlan.call.params.url, new Uint8Array())

  // Finding #26: bigintRatio & raoToNumber avoid Number() overflow/NaN and precision loss.
  assert.equal(bigintRatio(10n ** 350n, 10n ** 350n), 1)
  assert.equal(raoToNumber(10_000_000_000_000_000_000n), 10_000_000_000)
  const hugeGraph = new Metagraph(1, {
    netuid: 1, name: 'Big', symbol: 'BIG', block: 1, tempo: 10, last_step: 0, blocks_since_last_step: 1,
    owner_hotkey: bob.ss58Address, owner_coldkey: alice.ss58Address, network_registered_at: 0, max_uids: 1,
    tao_in: 3n * (10n ** 350n), alpha_in: 10n ** 350n, hotkeys: [],
  }, {})
  assert.equal(hugeGraph.price, 3)
})

test('Finding #21: PQ migration keyfile loaders reject symlinks and native savePasswordToEnvironment is removed', () => {
  const native = require('../native.cjs')
  assert.equal(native.savePasswordToEnvironment, undefined)
  const envName = 'BT_AUDIT_TEST_PASS_ENV'
  const prev = process.env[envName]
  try {
    const encoded = sdk.legacySavePasswordToEnvironment(envName, 's3cr3t!')
    assert.equal(process.env[envName], encoded)
    assert.equal(sdk.decodePasswordFromEnvironment(envName, encoded), 's3cr3t!')
  } finally {
    if (prev === undefined) delete process.env[envName]
    else process.env[envName] = prev
  }

  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'bt-pq-symlink-'))
  try {
    const realFile = path.join(tmp, 'real.key')
    const linkFile = path.join(tmp, 'link.key')
    const kp = sdk.PqMigrationKeypair.generate()
    kp.save(realFile, 'pw1234', Buffer.alloc(32, 7), true)
    fs.symlinkSync(realFile, linkFile)
    assert.throws(() => sdk.PqMigrationKeypair.load(linkFile, 'pw1234'), /without following symlinks|ELOOP|symlink/i)
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true })
  }
})
