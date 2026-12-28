// RemovePoolLiquidity must not ask for tUSD that the pool will not pay (audit 2026-12-28, M-1).
// `pay_tusd(.., keep_dust = true)` pays nothing when the account would stay below
// `Tusd.MinBalance`, and `remove_for` checks `min_tusd` on what arrived: a positive minimum
// on such a call fails it every time.
const test = require('node:test')
const assert = require('node:assert/strict')
const { prepareRailsIntent } = require('../dist/rails.js')

const SHARES = 10n ** 15n
const MIN_BALANCE = 10_000_000n
const context = { coldkey: 'holder', hotkey: 'hotkey', feePayer: 'holder' }

function reader({ held = 0n, bins = 1, tusdPerBin = 5_000_000n } = {}) {
  return {
    async query(pallet, item) {
      if (pallet === 'LiquidityBook' && item === 'Bins') return { shares: SHARES, tao: 10n ** 12n, tusd: tusdPerBin }
      if (pallet === 'Tusd' && item === 'Balances') return held
      throw new Error(`unexpected query ${pallet}.${item}`)
    },
    async queryMap(pallet, item) {
      assert.deepEqual([pallet, item], ['LiquidityBook', 'Positions'])
      return Array.from({ length: bins }, (_, i) => [['holder', i + 1], SHARES])
    },
    async constant(pallet, name) {
      assert.deepEqual([pallet, name], ['Tusd', 'MinBalance'])
      return MIN_BALANCE
    },
    async runtimeCall() { throw new Error('no runtime call expected') },
  }
}
const prepare = (fixture) => prepareRailsIntent('remove_pool_liquidity', { part: 'all', rate_tolerance: 0.05 }, fixture, context)
const calls = (call) => call.call === 'batch_all' ? call.params.calls : [call]

test('tUSD dust that the pool keeps is not a minimum, and the preview says so', async () => {
  const plan = await prepare(reader())
  assert.equal(plan.call.call, 'remove_liquidity')
  assert.equal(plan.call.params.min_tusd, 0n)
  assert.ok(plan.call.params.min_tao > 0n)
  assert.equal(plan.warnings.length, 1)
  assert.match(plan.warnings[0], /may stay in the pool/)
})

test('an account that holds tUSD keeps its tUSD minimum', async () => {
  const plan = await prepare(reader({ held: MIN_BALANCE }))
  assert.ok(plan.call.params.min_tusd > 0n)
  assert.deepEqual(plan.warnings, [])
})

test('each call of a batch counts the tUSD the earlier calls surely paid', async () => {
  const [first, last] = calls((await prepare(reader({ bins: 65, tusdPerBin: 6_000_000n }))).call)
  assert.ok(first.params.min_tusd > MIN_BALANCE)
  assert.ok(last.params.min_tusd > 0n && last.params.min_tusd < MIN_BALANCE)
  const dust = calls((await prepare(reader({ bins: 65, tusdPerBin: 100n }))).call)
  assert.deepEqual(dust.map(call => call.params.min_tusd), [0n, 0n])
})
