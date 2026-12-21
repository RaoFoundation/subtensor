const test = require('node:test')
const assert = require('node:assert/strict')
const { dispatchRead } = require('../dist/reads')
const { Balance } = require('../dist/balance')

const COLDKEY = '5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY'
const HOTKEY_A = '5FHneW46xGXgs5mUiveU4sbTyGBzmstUspZC92UhjJM694ty'
const HOTKEY_B = '5FLSigC9HGRKVhB9FiEo4Y3koPsNmBmLJbpXg2mp1hXcS59Y'

function lockState(locked_mass, last_update = 100) {
  return { locked_mass, conviction: { bits: 0 }, last_update }
}

function mockView({ queries = {}, maps = {}, runtime = {}, absent = [], omitHasStorage = false } = {}) {
  const get = (table, item, params = []) => {
    const name = item.join('.')
    if (absent.includes(name)) throw new Error(`Storage item ${name} not found`)
    const value = table[name]
    if (value instanceof Error) throw value
    return typeof value === 'function' ? value(params) : value ?? null
  }
  const view = {
    block: 100,
    at: async () => view,
    query: async (item, params) => get(queries, item, params),
    queryMap: async (item, params) => get(maps, item, params) ?? [],
    runtime: async (item, params) => get(runtime, item, params),
    balance: (amount, netuid = 0) => Balance.fromRao(amount, netuid),
  }
  if (!omitHasStorage) {
    view.hasStorage = async item => !absent.includes(item.join('.'))
  }
  return view
}

test('coldkey_lock and locks_for_coldkey discover fully separated BuyLongLockedCollateral', async () => {
  const view = mockView({
    maps: { 'SubtensorModule.Lock': [] },
    queries: {
      'Lending.HolderPositions': [['BuyLong', 3]],
      'Lending.BuyLongLockedCollateral': ([netuid, ck]) =>
        netuid === 3 && ck === COLDKEY ? [HOTKEY_A, lockState(5_000)] : null,
      'SubtensorModule.DecayingLock': ([ck, netuid]) => (ck === COLDKEY && netuid === 3 ? false : null),
    },
    runtime: {
      'StakeInfoRuntimeApi.get_coldkey_lock': ([ck, netuid]) =>
        ck === COLDKEY && netuid === 3 ? lockState(5_000) : null,
    },
  })

  const single = await dispatchRead(view, 'coldkey_lock', { coldkey_ss58: COLDKEY, netuid: 3 })
  assert.ok(single)
  assert.equal(single.hotkey, HOTKEY_A)
  assert.equal(single.netuid, 3)
  assert.equal(single.locked_alpha.rao, 5_000n)
  assert.equal(single.is_perpetual, true)

  const all = await dispatchRead(view, 'locks_for_coldkey', { coldkey_ss58: COLDKEY })
  assert.equal(all.length, 1)
  assert.equal(all[0].hotkey, HOTKEY_A)
  assert.equal(all[0].netuid, 3)
  assert.equal(all[0].locked_alpha.rao, 5_000n)
  assert.equal(all[0].is_perpetual, true)
})

test('partially separated BuyLongLockedCollateral deduplicates by subnet and returns combined lock', async () => {
  const view = mockView({
    maps: {
      'SubtensorModule.Lock': [[[1, HOTKEY_A], lockState(2_000)]],
    },
    queries: {
      'Lending.HolderPositions': [['Short', 2], [{ BuyLong: null }, 1], ['BuyLong', 5]],
      'Lending.BuyLongLockedCollateral': ([netuid, ck]) => {
        if (ck !== COLDKEY) return null
        if (netuid === 1) return [HOTKEY_A, lockState(3_000)]
        if (netuid === 5) return [HOTKEY_B, lockState(4_000)]
        return null
      },
      'SubtensorModule.DecayingLock': ([ck, netuid]) => {
        if (ck !== COLDKEY) return null
        if (netuid === 1) return true
        if (netuid === 5) return false
        return null
      },
    },
    runtime: {
      'StakeInfoRuntimeApi.get_coldkey_lock': ([ck, netuid]) => {
        if (ck !== COLDKEY) return null
        if (netuid === 1) return lockState(5_000)
        if (netuid === 5) return lockState(4_000)
        return null
      },
    },
  })

  const single = await dispatchRead(view, 'coldkey_lock', { coldkey_ss58: COLDKEY, netuid: 1 })
  assert.ok(single)
  assert.equal(single.hotkey, HOTKEY_A)
  assert.equal(single.locked_alpha.rao, 5_000n)
  assert.equal(single.is_perpetual, false)

  const all = await dispatchRead(view, 'locks_for_coldkey', { coldkey_ss58: COLDKEY })
  assert.deepEqual(
    all.map(r => [r.netuid, r.hotkey, r.locked_alpha.rao, r.is_perpetual]),
    [
      [1, HOTKEY_A, 5_000n, false],
      [5, HOTKEY_B, 4_000n, true],
    ],
  )
})

test('closed and unlocked buy-long positions return null / empty list', async () => {
  const closed = mockView({ maps: { 'SubtensorModule.Lock': [] } })
  assert.equal(await dispatchRead(closed, 'coldkey_lock', { coldkey_ss58: COLDKEY, netuid: 3 }), null)
  assert.deepEqual(await dispatchRead(closed, 'locks_for_coldkey', { coldkey_ss58: COLDKEY }), [])

  const unlocked = mockView({
    maps: { 'SubtensorModule.Lock': [] },
    queries: {
      'Lending.HolderPositions': [['BuyLong', 4]],
      'Lending.BuyLongLockedCollateral': null,
    },
  })
  assert.equal(await dispatchRead(unlocked, 'coldkey_lock', { coldkey_ss58: COLDKEY, netuid: 4 }), null)
  assert.deepEqual(await dispatchRead(unlocked, 'locks_for_coldkey', { coldkey_ss58: COLDKEY }), [])
})

test('pre-601 runtime without Lending collateral storage remains compatible', async () => {
  for (const omitHasStorage of [false, true]) {
    const view = mockView({
      absent: ['Lending.BuyLongLockedCollateral', 'Lending.HolderPositions'],
      omitHasStorage,
      maps: { 'SubtensorModule.Lock': [[[2, HOTKEY_A], lockState(1_500)]] },
      queries: { 'SubtensorModule.DecayingLock': false },
      runtime: {
        'StakeInfoRuntimeApi.get_coldkey_lock': ([ck, netuid]) =>
          ck === COLDKEY && netuid === 2 ? lockState(1_500) : null,
      },
    })

    assert.equal(await dispatchRead(view, 'coldkey_lock', { coldkey_ss58: COLDKEY, netuid: 9 }), null)
    const present = await dispatchRead(view, 'coldkey_lock', { coldkey_ss58: COLDKEY, netuid: 2 })
    assert.ok(present)
    assert.equal(present.hotkey, HOTKEY_A)
    assert.equal(present.locked_alpha.rao, 1_500n)

    const all = await dispatchRead(view, 'locks_for_coldkey', { coldkey_ss58: COLDKEY })
    assert.equal(all.length, 1)
    assert.equal(all[0].netuid, 2)
    assert.equal(all[0].locked_alpha.rao, 1_500n)
  }
})
