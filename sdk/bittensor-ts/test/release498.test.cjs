'use strict'

const assert = require('node:assert/strict')
const test = require('node:test')
const { buildIntent, checkIntentPolicy } = require('../dist/intents')
const { dispatchRead } = require('../dist/reads')
const { Balance } = require('../dist/balance')

const context = { coldkey: 'owner', hotkey: 'delegate' }
const prepare = (name, args, reader = {}) => buildIntent(name, args).prepare(reader, context)

test('channel commitments keep the exact target, ciphertext round, and coldkey burn ceiling', async () => {
  const args = { netuid: 9, mechid: 3, channel: 17, hotkey_ss58: 'validator', max_burn_tao: '0.000000042' }
  const plain = await prepare('set_channel_commitment', { ...args, data: 'ff01', encoding: 'hex' })
  assert.equal(plain.signerRole, 'coldkey')
  assert.deepEqual(plain.call, { pallet: 'Commitments', call: 'set_commitment_to', params: {
    netuid: 9, mecid: 3, channel: 17, hotkey: 'validator', max_burn: 42n, info: { fields: [{ Raw2: Uint8Array.of(255, 1) }] },
  } })
  assert.deepEqual(plain.spendByAccount, [{ address: 'owner', amountRao: 42n }])
  assert.match(checkIntentPolicy(plain, { maxSpendRao: 41n }).join(), /spend/)
  const timed = await prepare('set_channel_commitment', { ...args, data: 'a', reveal_round: 50 }, {
    encryptAtRound: async (data, round) => {
      assert.deepEqual([...data], [97])
      assert.equal(round, 50n)
      return { ciphertext: Uint8Array.of(8, 9), revealRound: 50n }
    },
  })
  assert.deepEqual(timed.call.params.info.fields, [{ TimelockEncrypted: { encrypted: Uint8Array.of(8, 9), reveal_round: 50n } }])
  assert.deepEqual((await prepare('set_channel_commitment', args)).call.params.info.fields, [])
  await assert.rejects(prepare('set_channel_commitment', { ...args, data: 'x'.repeat(513) }), /512 bytes/)
})

test('channel burn settings preserve raw U64F64 bits and TAO precision', async () => {
  const args = { netuid: 9, mechid: 3, channel: 17 }
  for (const [name, value, method, expected] of [
    ['min_burn', '0.000000001', 'min', 1n],
    ['increase_mult', '1.5', 'increase_mult', { bits: 3n << 63n }],
    ['increase_mult', '1.1', 'increase_mult', { bits: (11n << 64n) / 10n }],
    ['increase_mult', String(2n << 64n), 'increase_mult', { bits: 2n << 64n }],
    ['half_life', 17, 'half_life', 17],
  ]) {
    const plan = await prepare('set_commit_burn', { ...args, name, value })
    assert.deepEqual(plan.call.params, { netuid: 9, mecid: 3, channel: 17, value: expected })
    assert.equal(plan.call.call, 'sudo_set_commit_burn_' + method)
  }
})

test('delegated hash commitments are scoped to the validator and mechanism', async () => {
  const hash = '0x' + '11'.repeat(32)
  const args = { netuid: 9, mechid: 2, for_hotkey: 'validator', commit_hash: hash }
  const reader = { runtimeCall: async (api, method, keys) => {
    assert.equal(api, 'SubnetRegistrationRuntimeApi')
    assert.equal(method, 'get_mech_weight_delegate')
    assert.deepEqual(keys, [9, 2, 'validator'])
    return 'delegate'
  } }
  assert.deepEqual((await prepare('commit_weight_hash', args, reader)).call, {
    pallet: 'SubtensorModule', call: 'commit_mechanism_weights_for', params: { netuid: 9, mecid: 2, hotkey: 'validator', commit_hash: hash },
  })
  await assert.rejects(prepare('commit_weight_hash', args, { runtimeCall: async () => null }), /not the authorized/)
})

test('revealed channel data survives removal of the active registration', async () => {
  const seen = []
  const view = { block: 100, at: async () => view, balance: Balance.fromRao,
    query: async ([pallet, item], keys) => {
      seen.push(item)
      assert.equal(pallet, 'Commitments')
      assert.deepEqual(keys, [2 * 4096 + 9, 'validator', 7])
      return item === 'ChannelCommitmentOf' ? null : [['hello', 90n]]
    },
  }
  const record = await dispatchRead(view, 'channel_commitment', { netuid: 9, mechid: 2, channel: 7, hotkey_ss58: 'validator' })
  assert.deepEqual(record.revealed, [{ data: 'hello', block: 90 }])
  assert.deepEqual(seen, ['ChannelCommitmentOf', 'ChannelRevealedCommitments'])
})

test('multisig approval pins distinguish a new opening, a pending timepoint and a runtime upgrade', async () => {
  const { prepareMultisigApproval } = require('../dist/multisig-workflow')
  const { checkMultisigShield } = require('../dist/multisig-pins')
  let pending = null
  const when = { height: 21, index: 3 }
  const reader = {
    decodeAddress: key => new Uint8Array(32).fill(key === 'alice' ? 1 : 2),
    multisigAccount: () => ({ address: 'multisig' }), composeCall: async () => Uint8Array.of(1, 0), hashCallData: () => new Uint8Array(32),
    specVersion: () => 498, estimateWeight: async () => ({}), estimateFee: async () => 0n,
    constant: async () => 0n, query: async pallet => pallet === 'Multisig' ? pending : { data: { free: 10n } },
  }
  const request = { threshold: 2, signatories: ['alice', 'bob'], signerAddress: 'alice', call: { pallet: 'System', call: 'remark', params: { remark: [] } }, expectedSpecVersion: 498 }
  assert.equal((await prepareMultisigApproval(reader, { ...request, expectedTimepoint: null })).opening, true)
  pending = { when }
  assert.deepEqual((await prepareMultisigApproval(reader, { ...request, expectedTimepoint: when })).call.params.maybe_timepoint, when)
  await assert.rejects(prepareMultisigApproval(reader, { ...request, expectedTimepoint: null }), /timepoint/i)
  await assert.rejects(prepareMultisigApproval(reader, { ...request, expectedTimepoint: { ...when, index: 7 } }), /timepoint/i)
  await assert.rejects(prepareMultisigApproval(reader, { ...request, expectedSpecVersion: 497 }), /expectedSpecVersion/)
  await assert.rejects(prepareMultisigApproval(reader, { ...request, threshold: 1, expectedTimepoint: null }), /timepoint/i)
  assert.throws(() => checkMultisigShield({ expectedTimepoint: null }, true), /unshielded/)
})

test('a four-mechanism Null subnet admits 625 destinations per weight row', async () => {
  const { prepareWeights } = require('../dist/intent-weights')
  const state = { Uids: 0, ValidatorPermit: [true], SubnetEpochConsensus: 'Null',
    CommitRevealWeightsEnabled: false, WeightsSetRateLimit: 0, LastUpdate: [0],
    MinAllowedWeights: 700, MaxWeightsLimit: 65535, MechanismCountCurrent: 4, SubnetworkN: 900 }
  const reader = { query: async (_, item) => state[item], blockNumber: async () => 100, blockHash: async () => 'block100' }
  const submit = count => prepareWeights('set_weights', { netuid: 1, mechid: 2, raw_u16: true,
    uids: Array.from({ length: count }, (_, i) => i), weights: Array(count).fill(1) }, reader, context)
  assert.equal((await submit(625)).call.params.dests.length, 625)
  await assert.rejects(submit(626), /at most 625 weights/)
})

test('Node and browser snapshot runtime versions come from the reviewed block', async () => {
  const { Snapshot: NodeSnapshot } = require('../dist/client')
  const { Snapshot: BrowserSnapshot } = require('../dist/browser-client')
  const client = { runtimeAt: async block => { assert.equal(block, 'reviewed'); return { specVersion: 498 } } }
  for (const [Snapshot, field] of [[NodeSnapshot, 'blockHash'], [BrowserSnapshot, 'hash']]) {
    assert.equal(await Snapshot.prototype.specVersion.call({ client, [field]: 'reviewed' }), 498)
  }
})
