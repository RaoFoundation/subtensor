'use strict'
const test = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const path = require('node:path')
const { pathToFileURL } = require('node:url')

const sdk = require('../dist')
const browser = require('../dist/browser')
const { BrowserChainClient } = require('../dist/browser-client')
const { WorkflowClient } = require('../dist/node-workflows')
const { BridgeExtensionSigner } = require('../dist/extension-bridge')
const { dispatchRead } = require('../dist/reads')
const { buildIntent, checkIntentPolicy, intentFromJSON } = require('../dist/intents')
const { Balance } = require('../dist/balance')
const golden = require('../../python/tests/fixtures/golden.json')

const alice = sdk.Keypair.fromUri('//Alice')
const bob = sdk.Keypair.fromUri('//Bob')
const charlie = sdk.Keypair.fromUri('//Charlie')
const metadata = sdk.decodeOptionalOpaqueMetadata(Buffer.from(golden.metadata.v15_hex.slice(2), 'hex'))

async function ensureBrowser() {
  await browser.initBrowser(async () => {
    const bindings = await import(pathToFileURL(path.join(__dirname, '../dist/wasm/bittensor_core_wasm_bg.js')).href)
    const { instance } = await WebAssembly.instantiate(
      fs.readFileSync(path.join(__dirname, '../dist/wasm/bittensor_core_wasm_bg.wasm')),
      { './bittensor_core_wasm_bg.js': bindings },
    )
    bindings.__wbg_set_wasm(instance.exports)
    instance.exports.__wbindgen_start?.()
    const module = { ...bindings }
    delete module.default
    return module
  })
}
test.before(ensureBrowser)

function lendingView({ queries = {}, runtime = {}, moduleError } = {}) {
  const pinned = {
    block: 200,
    at: async () => pinned,
    hasStorage: async item => item.join('.') in queries || !item[1].startsWith('Missing'),
    query: async (item, params) => {
      const key = item.join('.')
      const value = queries[key]
      if (value instanceof Error) throw value
      return typeof value === 'function' ? value(params) : value ?? null
    },
    queryMap: async () => [],
    queryBatch: async () => [],
    runtime: async (item, params) => {
      const key = item.join('.')
      const value = runtime[key]
      if (value instanceof Error) throw value
      return typeof value === 'function' ? value(params) : value ?? null
    },
    constant: async () => 0n,
    moduleError,
    balance: (rao, netuid = 0) => Balance.fromRao(rao, netuid),
  }
  return pinned
}

test('all 14 Lending reads decode params, markets, positions, and quotes cleanly', async () => {
  const samplePos = {
    netuid: 3,
    notional: 5_000_000_000n,
    rate_bps: 750,
    ends_from: 500,
    ends_by: 600,
    custody: 'Hot',
    position: { kind: 'Lift', q: 2_000_000_000n, proceeds: 4_000_000_000n, collateral: 1_000_000_000n, lifted_tao: 5_000_000_000n, opened_at: 100, charge_by: 460, overdue: false },
  }
  const longPos = {
    netuid: 3,
    rate_bps: 800,
    ends_from: 700,
    ends_by: 800,
    sale_value: 3_000_000_000n,
    position: { hotkey: bob.ss58Address, lifted_tao: 2_000_000_000n, lifted_alpha: 1_000_000_000n, collateral: 2_500_000_000n, opened_at: 110, charge_by: 470 },
  }
  const view = lendingView({
    queries: {
      'Lending.ShortFunding': 'Lift',
      'Lending.ShortYieldPerRootProportion': 3,
      'Lending.LongYieldPerRootProportion': 4,
    },
    runtime: {
      'LendingRuntimeApi.params': {
        is_shorting_enabled: true,
        short: { cover_bps: 20_000, max_short_share_bps: 5_000, max_short_duration_blocks: 14_400 },
        lending: { min_notional: 100_000_000n, apr_bps: 500, yield_margin_bps: 100, rate_cap_bps: 10_000, charge_interval_blocks: 360 },
      },
      'LendingRuntimeApi.long_params': {
        is_longing_enabled: true,
        is_buy_longing_enabled: true,
        long: { dump_cover_bps: 5_000, max_long_share_bps: 4_000, max_long_duration_blocks: 14_400, apr_bps: 600, rate_cap_bps: 9_000 },
      },
      'LendingRuntimeApi.market_v2': {
        pool_tao: 10_000_000_000n,
        pool_alpha: 5_000_000_000n,
        spot_price: { bits: 2n << 64n },
        synthetic_outstanding: 1_000_000_000n,
        residual_alpha: 500_000_000n,
        short_proceeds_total: 2_000_000_000n,
        cap_room: 3_000_000_000n,
        staker_yield_bps: 400,
        long_staker_yield_bps: 300,
        base_rate_bps: 500,
        long_lift_total: 1_500_000_000n,
        long_cap_room: 2_500_000_000n,
        long_base_rate_bps: 650,
        in_emission_set: true,
        is_dissolving: false,
      },
      'LendingRuntimeApi.position': samplePos,
      'LendingRuntimeApi.positions_of': [samplePos],
      'LendingRuntimeApi.long_position': longPos,
      'LendingRuntimeApi.longs_of': [longPos],
      'LendingRuntimeApi.buy_long_position': longPos,
      'LendingRuntimeApi.buy_longs_of': [longPos],
      'LendingRuntimeApi.quote_open_short': { Ok: { proceeds: 2_000_000_000n, notional: 2_000_000_000n, cover: 2_500_000_000n, min_collateral: 500_000_000n } },
      'LendingRuntimeApi.quote_close_short': { Ok: { interest: 10_000_000n, cost: 1_000_000_000n, refund: 400_000_000n } },
      'LendingRuntimeApi.quote_open_long': { Ok: { lifted_alpha: 1_000_000_000n, required_alpha: 2_000_000_000n } },
      'LendingRuntimeApi.quote_close_long': { Ok: { interest_burned: 10_000_000n, alpha_sold: 100_000_000n, lifted_tao: 1_000_000_000n, lifted_alpha: 1_000_000_000n, collateral_returned: 900_000_000n } },
      'LendingRuntimeApi.quote_open_buy_long': { Ok: { lifted_alpha: 1_000_000_000n, required_alpha: 2_000_000_000n, alpha_bought: 800_000_000n } },
      'LendingRuntimeApi.quote_close_buy_long': { Ok: { interest_burned: 10_000_000n, interest_alpha_sold: 50_000_000n, lifted_tao: 1_000_000_000n, alpha_sold: 500_000_000n, lifted_alpha: 1_000_000_000n, collateral_returned: 900_000_000n } },
    },
  })

  const params = await dispatchRead(view, 'lending_params', {})
  assert.equal(params.shorting_enabled, true)
  assert.equal(params.longing_enabled, true)
  assert.equal(params.buy_longing_enabled, true)
  assert.equal(params.short_funding, 'lift')
  assert.equal(params.short_yield_per_root_proportion, 3)
  assert.equal(params.long_yield_per_root_proportion, 4)
  assert.equal(params.lending.min_notional_tao.rao, 100_000_000n)
  assert.equal(params.long.rate_cap_bps, 9_000)

  const market = await dispatchRead(view, 'lending_market', { netuid: 3 })
  assert.equal(market.spot_price, 2)
  assert.equal(market.long_borrowed_tao.rao, 1_500_000_000n)
  assert.equal((await dispatchRead(view, 'short_position', { netuid: 3, coldkey_ss58: alice.ss58Address })).kind, 'lift')
  assert.equal((await dispatchRead(view, 'short_positions', { coldkey_ss58: alice.ss58Address })).length, 1)
  assert.equal((await dispatchRead(view, 'long_position', { netuid: 3, coldkey_ss58: alice.ss58Address })).collateral_value_tao.rao, 3_000_000_000n)
  assert.equal((await dispatchRead(view, 'long_positions', { coldkey_ss58: alice.ss58Address })).length, 1)
  assert.equal((await dispatchRead(view, 'buy_long_position', { netuid: 3, coldkey_ss58: alice.ss58Address })).amount_tao.rao, 2_000_000_000n)
  assert.equal((await dispatchRead(view, 'buy_long_positions', { coldkey_ss58: alice.ss58Address })).length, 1)
  assert.equal((await dispatchRead(view, 'quote_open_short', { netuid: 3, amount_alpha: '2' })).proceeds_tao.rao, 2_000_000_000n)
  assert.equal((await dispatchRead(view, 'quote_close_short', { netuid: 3, coldkey_ss58: alice.ss58Address })).buyback_cost_tao.rao, 1_000_000_000n)
  assert.equal((await dispatchRead(view, 'quote_open_long', { netuid: 3, amount_tao: '2', collateral_alpha: '1' })).required_alpha.rao, 2_000_000_000n)
  assert.equal((await dispatchRead(view, 'quote_close_long', { netuid: 3, coldkey_ss58: alice.ss58Address })).collateral_returned_alpha.rao, 900_000_000n)
  assert.equal((await dispatchRead(view, 'quote_open_buy_long', { netuid: 3, amount_tao: '2', collateral_alpha: '1' })).bought_alpha.rao, 800_000_000n)
  assert.equal((await dispatchRead(view, 'quote_close_buy_long', { netuid: 3, coldkey_ss58: alice.ss58Address })).repay_alpha_sold.rao, 500_000_000n)

  // Missing metadata fallback for v1 market and RPC error propagation.
  const v1View = lendingView({
    runtime: {
      'LendingRuntimeApi.market_v2': new Error('RuntimeApi method LendingRuntimeApi.market_v2 not found'),
      'LendingRuntimeApi.market': {
        pool_tao: 5n, pool_alpha: 2n, spot_price: { bits: 1n << 64n }, synthetic_outstanding: 0n,
        residual_alpha: 0n, short_proceeds_total: 0n, cap_room: 1n, staker_yield_bps: 100, base_rate_bps: 200,
        in_emission_set: false, is_dissolving: false,
      },
    },
  })
  assert.equal((await dispatchRead(v1View, 'lending_market', { netuid: 1 })).long_staker_yield_bps, 100)
  const rpcFailed = lendingView({ runtime: { 'LendingRuntimeApi.market_v2': new Error('RPC unavailable') } })
  await assert.rejects(dispatchRead(rpcFailed, 'lending_market', { netuid: 1 }), /RPC unavailable/)
})

test('Lending intents support --tao and --alpha binary search, validation, and root param warnings', async () => {
  const quoteFn = ([_netuid, tao, collateral]) => {
    if (tao > 3_000_000_000n) return { Err: { Module: { index: 7, error: [1, 0, 0, 0] } } }
    return { Ok: { lifted_alpha: tao, required_alpha: tao * 2n, alpha_bought: tao } }
  }
  const reader = {
    blockHash: async () => '0x' + '11'.repeat(32),
    query: async (_p, item) => item === 'Account' ? { data: { free: 10_000_000_000n } } : null,
    moduleError: async () => ({ name: 'LongInterestCapExceeded', docs: ['Long interest cap exceeded'] }),
    runtimeCall: async (_api, method, params) => {
      if (method === 'get_stake_info_for_hotkey_coldkey_netuid') return { stake: 5_000_000_000n }
      if (method === 'market') return { base_rate_bps: 500n, long_base_rate_bps: 650n, long_cap_room: 10_000_000_000n }
      if (method === 'quote_open_long' || method === 'quote_open_buy_long') return quoteFn(params)
      if (method === 'params') {
        return {
          short: { cover_bps: 20_000n, max_short_share_bps: 5_000n, max_short_duration_blocks: 14_400n },
          lending: { min_notional: 100_000_000n, apr_bps: 500n, yield_margin_bps: 100n, rate_cap_bps: 10_000n, charge_interval_blocks: 360n },
        }
      }
      if (method === 'long_params') {
        return { long: { dump_cover_bps: 5_000n, max_long_share_bps: 5_000n, max_long_duration_blocks: 14_400n, apr_bps: 500n, rate_cap_bps: 10_000n } }
      }
      throw new Error(`unexpected runtime call ${method}`)
    },
  }
  const ctx = { coldkey: alice.ss58Address, hotkey: bob.ss58Address }

  assert.throws(() => buildIntent('open_long', { netuid: 3, hotkey_ss58: bob.ss58Address, tao: '1', alpha: '1' }), /not both/)
  assert.throws(() => buildIntent('open_long', { netuid: 3, hotkey_ss58: bob.ss58Address, alpha: '1', collateral: '1' }), /not both/)
  assert.throws(() => buildIntent('open_long', { netuid: 3, hotkey_ss58: bob.ss58Address, tao: '1', collateral: Balance.fromTao('1') }), /alpha|netuid 3/i)
  assert.throws(() => buildIntent('open_short', { netuid: 3, alpha: Balance.fromAlpha('1', 2) }), /netuid 3/i)

  const longByTao = await buildIntent('open_long', { netuid: 3, hotkey_ss58: bob.ss58Address, tao: '2' }).prepare(reader, ctx)
  assert.equal(longByTao.call.call, 'open_long')
  assert.equal(longByTao.call.params.lifted_tao, 2_000_000_000n)
  assert.equal(longByTao.call.params.collateral_alpha, 2_100_000_000n)
  assert.deepEqual(longByTao.violations, [])

  const buyLongByAlpha = await buildIntent('open_buy_long', { netuid: 3, hotkey_ss58: bob.ss58Address, alpha: '2.1', rate_tolerance: 0.05 }).prepare(reader, ctx)
  assert.equal(buyLongByAlpha.call.call, 'open_buy_long')
  assert.equal(buyLongByAlpha.call.params.collateral_alpha, 2_100_000_000n)
  assert.equal(buyLongByAlpha.call.params.lifted_tao, 2_000_000_000n)
  assert.equal(buyLongByAlpha.call.params.min_alpha_out, 1_900_000_000n)
  assert.deepEqual(buyLongByAlpha.violations, [])

  const raisedLending = await buildIntent('set_lending_params', { apr_bps: 700, min_notional_tao: '0.2' }).prepare(reader, ctx)
  assert.equal(raisedLending.call.pallet, 'Sudo')
  assert.equal(raisedLending.call.params.call.call, 'set_lending_params')
  assert.equal(raisedLending.call.params.call.params.params.apr_bps, 700)
  assert.equal(raisedLending.call.params.call.params.params.min_notional, 200_000_000n)
  assert.match(raisedLending.warnings.join(';'), /raises apr_bps/)

  await assert.rejects(buildIntent('set_lending_params', { apr_bps: 11_000 }).prepare(reader, ctx), /10000/)
  await assert.rejects(buildIntent('set_lending_params', { apr_bps: 600, rate_cap_bps: 500 }).prepare(reader, ctx), /rate_cap_bps/)
})

test('Gamma v507 reads and intents handle balances, transfers, deposits, and u64 overflow guards', async () => {
  const missingView = lendingView({ runtime: { 'GammaRuntimeApi.get_gamma_balances': new Error('RuntimeApi method GammaRuntimeApi.get_gamma_balances not found') } })
  assert.deepEqual(await dispatchRead(missingView, 'gamma_balances', { coldkey_ss58: alice.ss58Address }), [])
  const errView = lendingView({ runtime: { 'GammaRuntimeApi.get_gamma_balances': new Error('RPC unavailable') } })
  await assert.rejects(dispatchRead(errView, 'gamma_balances', { coldkey_ss58: alice.ss58Address }), /RPC unavailable/)
  const okView = lendingView({ runtime: { 'GammaRuntimeApi.get_gamma_balances': [[2, 1_500_000_000n], { netuid: 4, balance: 2_000_000_000n }] } })
  const balances = await dispatchRead(okView, 'gamma_balances', { coldkey_ss58: alice.ss58Address })
  assert.deepEqual(balances, [{ netuid: 2, balance_gamma: '1.5' }, { netuid: 4, balance_gamma: '2' }])

  const r = {
    blockHash: async () => '0x' + '11'.repeat(32),
    decodeAddress: sdk.publicKeyFromSs58,
    query: async (_p, item, params) => {
      if (item === 'GammaBalances') return 5_000_000_000n
      if (item === 'GammaDeposits') return params[1] === alice.ss58Address ? { coldkey: alice.ss58Address, spender: alice.ss58Address, balance: 4_000_000_000n, daily_spend_cap: null } : null
      if (item === 'Owner') return params[0] === bob.ss58Address ? bob.ss58Address : alice.ss58Address
      return null
    },
  }
  const dep = await buildIntent('deposit_gamma', { netuid: 2, hotkey_ss58: alice.ss58Address, amount_gamma: '2' }).prepare(r, { coldkey: alice.ss58Address })
  assert.equal(dep.call.call, 'deposit_gamma')
  assert.equal(dep.call.params.amount, 2_000_000_000n)
  const wdr = await buildIntent('withdraw_gamma', { netuid: 2, hotkey_ss58: alice.ss58Address, amount_gamma: '1' }).prepare(r, { coldkey: alice.ss58Address })
  assert.equal(wdr.call.call, 'withdraw_gamma')
  const xfer = await buildIntent('transfer_gamma', { netuid: 2, dest_coldkey_ss58: bob.ss58Address, destination_hotkey_ss58: bob.ss58Address, amount_gamma: '1.5' }).prepare(r, { coldkey: alice.ss58Address })
  assert.equal(xfer.call.call, 'transfer_gamma')
  assert.equal(xfer.call.params.destination_coldkey, bob.ss58Address)
  assert.equal(xfer.call.params.destination_hotkey, bob.ss58Address)
  assert.equal(xfer.call.params.origin_hotkey, null)
  assert.equal(xfer.violations.length, 0)
  const over = {
    ...r,
    query: async (_p, item) => item === 'GammaBalances' ? 5_000_000_000n : item === 'GammaDeposits' ? { coldkey: alice.ss58Address, spender: alice.ss58Address, balance: (1n << 64n) - 500_000_000n, daily_spend_cap: null } : alice.ss58Address,
  }
  const overPlan = await buildIntent('deposit_gamma', { netuid: 2, hotkey_ss58: alice.ss58Address, amount_gamma: '1' }).prepare(over, { coldkey: alice.ss58Address })
  assert.match(overPlan.violations.join(';'), /u64/)
})

test('burned_register, crowdloan guard, remark, disassociate_hotkey, set_children, and swap_coldkey preflight enforce v507 invariants', async () => {
  const regIntent = buildIntent('burned_register', { netuid: 7, hotkey_ss58: bob.ss58Address, max_burn_tao: '2.5' })
  const regPlan = await regIntent.prepare({ query: async () => 0 }, { coldkey: alice.ss58Address })
  assert.equal(regPlan.call.call, 'register_limit')
  assert.equal(regPlan.call.params.limit_price, 2_500_000_000n)
  assert.equal(regPlan.spendRao, 2_500_000_000n)
  assert.equal(regPlan.mevShieldRequired, true)

  assert.throws(() => buildIntent('create_crowdloan', { deposit_tao: '1', min_contribution_tao: '1', cap_tao: '10', end: 500, call: { op: 'burned_register', netuid: 1, hotkey_ss58: bob.ss58Address } }), /burned registration/)
  assert.throws(() => buildIntent('create_crowdloan', { deposit_tao: '1', min_contribution_tao: '1', cap_tao: '10', end: 500, call: { op: 'batch', intents: [{ op: 'burned_register', netuid: 1, hotkey_ss58: bob.ss58Address }] } }), /burned registration/)
  assert.throws(() => sdk.validateRawRegistrationCall({ pallet: 'Crowdloan', call: 'create', params: { call: { pallet: 'SubtensorModule', call: 'register_limit', params: { netuid: 1, hotkey: bob.ss58Address, limit_price: 1n } } } }), /burned registration/)

  const rem = await buildIntent('remark', { remark: 'hello v507' }).prepare({ query: async () => null }, { coldkey: alice.ss58Address })
  assert.equal(rem.call.pallet, 'System')
  assert.equal(rem.call.call, 'remark_with_event')

  const dis = await buildIntent('disassociate_hotkey', { hotkey_ss58: bob.ss58Address }).prepare({
    decodeAddress: sdk.publicKeyFromSs58,
    query: async (_p, item) => item === 'Owner' ? alice.ss58Address : null,
  }, { coldkey: alice.ss58Address })
  assert.equal(dis.call.call, 'disassociate_hotkey')
  assert.deepEqual(dis.violations, [])

  const childrenPlan = await buildIntent('set_children', { netuid: 1, hotkey_ss58: bob.ss58Address, children: [['0.5', charlie.ss58Address]] }).prepare({ query: async () => null }, { coldkey: alice.ss58Address })
  assert.equal(childrenPlan.call.params.children[0][0], (1n << 63n) - 1n)

  const conflictReader = {
    decodeAddress: sdk.publicKeyFromSs58,
    query: async (_p, item) => {
      if (item === 'Proxies') return [[{ delegate: charlie.ss58Address, proxy_type: 'NonTransfer', delay: 0 }], 0n]
      return null
    },
  }
  const swapPlan = await buildIntent('swap_coldkey', { new_coldkey_ss58: bob.ss58Address }).prepare(conflictReader, { coldkey: alice.ss58Address, feePayer: charlie.ss58Address })
  assert.equal(swapPlan.call.call, 'swap_coldkey')
  assert.match(swapPlan.violations.join(';'), /Any proxy grant with delay 0/)
})

test('proxied Shield carrier, fee sponsorship, raw registration guard, PQ Aura fallback guard, and bridge shieldStage', async t => {
  sdk.validateCarrierOptions({ proxiedCarrier: true, proxyFor: bob.ss58Address, proxyType: 'Staking', mevShield: true })
  assert.throws(() => sdk.validateCarrierOptions({ proxiedCarrier: true, mevShield: true }), /requires proxyFor/)
  assert.throws(() => sdk.validateCarrierOptions({ carrierReal: bob.ss58Address, mevShield: false }), /requires mevShield/)
  assert.deepEqual(sdk.resolveCarrierTarget({ proxiedCarrier: true, proxyFor: bob.ss58Address, proxyType: 'Staking', mevShield: true }), { carrierReal: bob.ss58Address, carrierProxyType: 'Staking' })

  const carrier = sdk.composeShieldCarrierDescriptor(new Uint8Array([1, 2, 3]), bob.ss58Address, 'Staking')
  assert.equal(carrier.pallet, 'Proxy')
  assert.equal(carrier.call, 'proxy')
  assert.equal(carrier.params.call.pallet, 'MevShield')

  const payerReader = {
    blockHash: async () => '0x' + 'aa'.repeat(32),
    decodeAddress: sdk.publicKeyFromSs58,
    storageExists: async (_pallet, item) => item === 'RealPaysFeeConsentV1',
    query: async (_pallet, item) => {
      if (item === 'Proxies') return [[{ delegate: alice.ss58Address, proxy_type: 'Staking', delay: 0 }], 0n]
      return null
    },
  }
  assert.equal(await sdk.resolveShieldCarrierFeePayer(payerReader, bob.ss58Address, alice.ss58Address), bob.ss58Address)
  const excludedReader = { ...payerReader, query: async () => [[{ delegate: alice.ss58Address, proxy_type: 'Validate', delay: 0 }], 0n] }
  assert.equal(await sdk.resolveShieldCarrierFeePayer(excludedReader, bob.ss58Address, alice.ss58Address), alice.ss58Address)

  await assert.rejects(
    sdk.ensureShieldFallbackAllowed({ hasStorage: async () => true, storageExists: async () => true }, '0x' + 'aa'.repeat(32)),
    /PQ Aura/,
  )
  await sdk.ensureShieldFallbackAllowed({ hasStorage: async () => true, storageExists: async () => false }, '0x' + 'aa'.repeat(32))

  assert.throws(() => sdk.validateRawRegistrationCall({ pallet: 'SubtensorModule', call: 'burned_register', params: { netuid: 1, hotkey: bob.ss58Address } }), /register_limit/)
  assert.deepEqual(sdk.validateRawRegistrationCall({ pallet: 'SubtensorModule', call: 'register_limit', params: { netuid: 1, hotkey: bob.ss58Address, limit_price: 1n } }), { requiresShield: true })

  // Node raw client rejects uncapped burned_register and requires shield on register_limit.
  const rawClient = new sdk.Client('local')
  rawClient.runtimeAt = async () => ({ ss58Format: 42 })
  await assert.rejects(rawClient.submit({ pallet: 'SubtensorModule', call: 'burned_register', params: { netuid: 1, hotkey: bob.ss58Address } }, alice, { allowRawCall: true }), /register_limit/)
  await assert.rejects(rawClient.submit({ pallet: 'SubtensorModule', call: 'register_limit', params: { netuid: 1, hotkey: bob.ss58Address, limit_price: 1n } }, alice, { allowRawCall: true, mevShield: false }), /MEV shielding/)
  await rawClient.close()

  // BridgeExtensionSigner forwards shield stages 1 and 2 explicitly.
  const seenStages = []
  const ext = new BridgeExtensionSigner({ address: alice.ss58Address, source: 'test' }, {
    signExtrinsicPayload: async (_payload, opts) => { seenStages.push(opts); return { signature: '0x01' } },
  })
  ext.setShieldStage(1); await ext.signPayload({ address: alice.ss58Address })
  ext.setShieldStage(2); await ext.signPayload({ address: alice.ss58Address })
  ext.setShieldStage(0)
  assert.equal(seenStages[0].moreComing, true)
  assert.match(seenStages[0].stage, /1 of 2/)
  assert.equal(seenStages[1].moreComing, false)
  assert.match(seenStages[1].stage, /2 of 2/)

  // Node WorkflowClient submit with proxiedCarrier sends Proxy.proxy carrier and exposes shield_carrier_real.
  const { IntentCall, Policy } = require('../dist/transaction')
  const { encodeIntentCall } = require('../dist/intents')
  const { toWire } = require('../dist/wire')
  const fromDescriptor = IntentCall.fromDescriptor, fromPolicy = Policy.from
  IntentCall.fromDescriptor = (_native, call) => ({ pallet: call.pallet, function: call.call, params: call.params })
  Policy.from = () => ({ check: () => [] })
  t.after(() => { IntentCall.fromDescriptor = fromDescriptor; Policy.from = fromPolicy })

  const runtime = new sdk.Runtime(metadata, 419, 1, 42)
  const wfClient = new sdk.Client('local')
  const signedCalls = []
  wfClient.runtimeAt = async () => runtime
  wfClient.blockHash = async () => '0x' + '11'.repeat(32)
  wfClient.blockNumber = async () => 40
  wfClient.blockTime = async () => 12
  wfClient.composeCall = async (p, f, args) => runtime.composeCall(p, f, args)
  wfClient.query = async (p, item) => {
    if (p === 'MevShield' && item === 'NextKey') return Buffer.alloc(1184, 0x42)
    if (p === 'Proxy' && item === 'Proxies') return [[{ delegate: alice.ss58Address, proxy_type: 'Any', delay: 0 }], 0n]
    if (p === 'System' && item === 'Account') return { data: { free: 100_000_000_000n } }
    return null
  }
  wfClient.rpc = async (method) => {
    if (method === 'state_getStorageHash') return null
    if (method === 'state_getKeysPaged') return []
    if (method === 'payment_queryInfo') return { partialFee: '100', weight: { refTime: 10, proofSize: 2 } }
    throw new Error(`unexpected rpc ${method}`)
  }
  const signingPlan = (data, publicKey) => ({ runtime: runtime.handle, publicKey, callData: data, cryptoType: 1, feeRao: 100n, txParams: { era: toWire('00'), nonce: 5n, tip: 0n } })
  wfClient.requireNativeClient = async () => ({
    accountNextIndex: async () => 5,
    reserveNonces: async () => 5,
    invalidateNonce: async () => {},
    externalSigningPlanForIntent: async (call, _address, publicKey) => signingPlan(await encodeIntentCall({ pallet: call.pallet, call: call.function, params: call.params }, (p, f, args) => runtime.composeCall(p, f, args)), publicKey),
    externalSigningPlan: async (data, _address, publicKey) => signingPlan(data, publicKey),
    estimateFeeExternal: async () => 100n,
  })
  wfClient.signExtrinsic = async (call) => {
    signedCalls.push(call)
    return { bytes: Buffer.alloc(128), hash: Buffer.alloc(32, signedCalls.length) }
  }
  wfClient.submitSigned = async () => ({ status: 'submitted', message: 'ok', events: [], extrinsicHash: 'carrier' })
  const wf = new WorkflowClient(wfClient)
  const wfRes = await wf.execute(buildIntent('transfer', { dest_ss58: charlie.ss58Address, amount_tao: '1' }), alice, {
    proxyFor: bob.ss58Address,
    proxyType: 'Any',
    proxiedCarrier: true,
    mevShield: true,
    waitForInclusion: false,
  })
  assert.equal(wfRes.data.shield_carrier_real, bob.ss58Address)
  const outerDesc = runtime.decodeCall(signedCalls[1])
  assert.equal(outerDesc.call_module, 'Proxy')
  assert.equal(outerDesc.call_args.find(a => a.name === 'call').value.call_module, 'MevShield')
  await wfClient.close()
})

test('services client loads, validates, resolves $refs, signs btauth/1 requests, and checks balances in Node and browser', async () => {
  const doc = {
    name: 'Demo Service',
    description: 'v507 test service',
    publishers: [{ netuid: 1, hotkey: bob.ss58Address }],
    services: [{ type: 'openapi', spec: 'http://127.0.0.1:8080/openapi.json' }],
    payments: [{ type: 'gamma', signature: 'btauth/1', balance: 'http://127.0.0.1:8080/balance' }],
  }
  const spec = {
    openapi: '3.0.3',
    info: { title: 'Demo', version: '1.0' },
    servers: [{ url: 'http://127.0.0.1:8080' }],
    components: {
      securitySchemes: { btauth: { type: 'apiKey', in: 'header', name: 'X-Bittensor-Signature' } },
      schemas: { AskRequest: { type: 'object', required: ['prompt'], properties: { prompt: { type: 'string' } } } },
    },
    security: [{ btauth: [] }],
    paths: {
      '/ask': {
        post: {
          operationId: 'ask_model',
          summary: 'Ask the model',
          requestBody: { required: true, content: { 'application/json': { schema: { $ref: '#/components/schemas/AskRequest' } } } },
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
    if (url.includes('/balance')) {
      if (!init.headers['X-Bittensor-Signature']) return { status: 401, headers: {}, url, arrayBuffer: async () => Buffer.from('{}') }
      return { status: 200, headers: { 'content-type': 'application/json' }, url, arrayBuffer: async () => Buffer.from(JSON.stringify({ hotkey: alice.ss58Address, balance_gamma: '3.5' })) }
    }
    return { status: 200, headers: { 'content-type': 'application/json' }, url, arrayBuffer: async () => Buffer.from(JSON.stringify({ reply: 'pong' })) }
  }
  const readClient = {
    network: 'local',
    at: async () => ({
      read: async (name) => name === 'services' ? { [bob.ss58Address]: { url: 'http://127.0.0.1:8080/doc.json', owner: bob.ss58Address } } : null,
      queryMap: async () => [[[1, bob.ss58Address], { url: 'http://127.0.0.1:8080/doc.json' }]],
    }),
  }

  for (const svcApi of [sdk.services, browser.services]) {
    seen.length = 0
    // On-chain private/HTTP URLs must be rejected by default even on a local node.
    await assert.rejects(svcApi.load(readClient, 1, bob.ss58Address, { fetch: fakeFetch }), /must use https/)
    const service = await svcApi.load(readClient, 1, bob.ss58Address, { fetch: fakeFetch, allowPrivateUrls: true })
    const tool = service.tool('ask_model')
    assert.ok(tool.input_schema.$defs.components_schemas_AskRequest)
    const bal = await service.balance(alice.ss58Address, { signer: alice, fetch: fakeFetch })
    assert.equal(bal.balance_gamma, '3.5')
    const resp = await service.call('ask_model', { prompt: 'hi' }, { signer: alice, fetch: fakeFetch })
    assert.deepEqual(resp.json(), { reply: 'pong' })
    const callHeaders = seen.at(-1).init.headers
    const verified = await sdk.httpAuth.verify(callHeaders, seen.at(-1).init.body, {
      method: 'POST', path: '/ask', selfHotkeySs58: bob.ss58Address, nowNs: BigInt(callHeaders['X-Bittensor-Nonce']),
      expectedCryptoType: alice.cryptoType,
      nonceStore: new sdk.InMemoryNonceStore(),
    })
    assert.equal(verified.hotkeySs58, alice.ss58Address)
  }

  await assert.rejects(sdk.services.loadUrl('http://example.test/doc.json', { fetch: fakeFetch }), /must use https/)
})

test('PQ migration keypairs, EVM-PQ derivations, and currentEpochWithLookahead match across Node and WASM', async () => {
  const mnemonic = 'bottom drive obey lake curtain smoke basket hold race lonely fit walk'
  const genesis = Buffer.alloc(32, 0x33)

  const nodeSlh = sdk.SlhPqMigrationKeypair.fromMnemonic(mnemonic)
  const wasmSlh = browser.SlhPqMigrationKeypair.fromMnemonic(mnemonic)
  assert.deepEqual(Uint8Array.from(nodeSlh.publicKey), wasmSlh.publicKey)
  assert.equal(sdk.pqSlhMigrationSignatureVersion(), browser.pqSlhMigrationSignatureVersion())

  const nodeMldsa = sdk.MlDsa44PqMigrationKeypair.fromMnemonic(mnemonic)
  const wasmMldsa = browser.MlDsa44PqMigrationKeypair.fromMnemonic(mnemonic)
  assert.deepEqual(Uint8Array.from(nodeMldsa.publicKey), wasmMldsa.publicKey)
  assert.equal(sdk.pqMlDsa44SignatureVersion(), browser.pqMlDsa44SignatureVersion())

  const nodeEvmBind = sdk.evmBindFromMnemonic(mnemonic, genesis)
  const wasmEvmBind = browser.evmBindFromMnemonic(mnemonic, genesis)
  assert.deepEqual(Uint8Array.from(nodeEvmBind.h160), wasmEvmBind.h160)
  assert.deepEqual(Uint8Array.from(nodeEvmBind.mappedAccount), wasmEvmBind.mappedAccount)
  assert.deepEqual(Uint8Array.from(nodeEvmBind.pqPublic), wasmEvmBind.pqPublic)

  const epochState = { currentBlock: 100n, subnetEpochIndex: 4n, lastEpochBlock: 100n, pendingEpochAt: 100n, tempo: 360, blocksSinceLastStep: 10n }
  assert.equal(sdk.currentEpochWithLookahead(epochState, 100n), browser.currentEpochWithLookahead(epochState, 100n))
  assert.equal(new BrowserChainClient('local').constructor, BrowserChainClient)
})
