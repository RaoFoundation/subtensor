const test = require('node:test')
const assert = require('node:assert/strict')
const sdk = require('../dist/index.js')

const { Keypair, CRYPTO_ED25519, CRYPTO_SR25519, createMessagingClient, publicKeyFromSs58, ss58FromPublic } = sdk

function makeSeedKey(seedByte, cryptoType) {
  return Keypair.fromSeed(Uint8Array.from(Array(32).fill(seedByte)), cryptoType)
}

test('TS messaging: proxy DM, private groups, moderation, and live subscriptions', async () => {
  const genesis = '0x' + '11'.repeat(32)
  const spaceHex = '0x' + 'aa'.repeat(32)
  const alice = makeSeedKey(1, CRYPTO_SR25519)
  const coldkeyB = makeSeedKey(2, CRYPTO_SR25519)
  const proxyB = makeSeedKey(3, CRYPTO_ED25519)
  const stored = []

  const host = {
    async genesisHash() {
      return genesis
    },
    async query(pallet, item, params) {
      if (pallet === 'Proxy' && item === 'Proxies' && params[0] === coldkeyB.ss58Address) {
        return [[{ delegate: proxyB.ss58Address, proxy_type: 'Messaging', delay: 0 }], 0]
      }
      return [[], 0]
    },
    async runtime(api, method, params) {
      if (api === 'MessagingRuntimeApi' && method === 'messaging_can_sign') {
        return params[0] === coldkeyB.ss58Address && params[1] === proxyB.ss58Address
      }
      return false
    },
    async rpc(method, params) {
      if (method === 'statement_submit') {
        stored.push(params[0])
        return 'new'
      }
      if (method === 'statement_read') {
        return { statements: [...stored], nextCursor: null, truncated: false }
      }
      if (method === 'statement_status') {
        return {
          archive: false,
          retentionMs: 2592000000,
          maxStoreBytes: 17179869184,
          globalBytes: 1024,
          diskHorizonMs: 0,
          caughtUp: true,
          account: { usedBytes: 512, budgetBytes: 262144, remainingBytes: 261632, tokenBucketBytes: 262144 },
        }
      }
      throw new Error(`unexpected rpc ${method}`)
    },
    async rpcSubscribe(_sub, _params, _unsub, onEvent) {
      queueMicrotask(() => {
        onEvent({ page: { statements: stored.slice(0, 1), nextCursor: null, truncated: false } })
        onEvent({ caughtUp: true })
        for (const raw of stored.slice(1)) onEvent({ statement: raw })
      })
      return async () => {}
    },
  }

  const msg = createMessagingClient(host, { publicKeyFromSs58, ss58FromPublic })

  // 1. Cross-scheme sr25519 -> ed25519 proxy DM roundtrip
  await msg.sendDm(alice, coldkeyB.ss58Address, 'hello offline coldkey')
  const inbox = await msg.readInbox(proxyB)
  assert.deepEqual(inbox.messages.map(m => m.text), ['hello offline coldkey'])

  await msg.sendDm(proxyB, alice.ss58Address, 'reply from proxy', { author: coldkeyB.ss58Address })
  const thread = await msg.readDm(alice, coldkeyB.ss58Address)
  assert.deepEqual(
    new Set(thread.messages.map(m => m.text)),
    new Set(['hello offline coldkey', 'reply from proxy']),
  )

  // 2. Symmetric-key private group + DM invite + live subscription
  stored.length = 0
  const group = await msg.createGroup()
  await msg.inviteGroup(alice, coldkeyB.ss58Address, group.groupKey, { name: 'ops' })
  const invInbox = await msg.readInbox(proxyB)
  assert.deepEqual(JSON.parse(invInbox.messages[0].text), {
    type: 'group_invite',
    groupKey: group.groupKey,
    name: 'ops',
  })

  stored.length = 0
  await msg.sendGroup(alice, group.groupKey, 'group-1')
  await msg.sendGroup(proxyB, group.groupKey, 'group-2', { author: coldkeyB.ss58Address })
  const gpage = await msg.readGroup(group.groupKey)
  assert.deepEqual(new Set(gpage.messages.map(m => m.text)), new Set(['group-1', 'group-2']))

  const ac = new AbortController()
  const subEvents = []
  for await (const ev of msg.subscribeGroup(group.groupKey, { signal: ac.signal })) {
    subEvents.push(ev)
    if (subEvents.length === 3) ac.abort()
  }
  assert.deepEqual(subEvents.map(e => e.kind), ['page', 'caughtUp', 'message'])
  assert.equal(subEvents[0].page.messages[0].text, 'group-1')
  assert.equal(subEvents[2].message.text, 'group-2')

  // 3. Public message, moderation, and status
  stored.length = 0
  const pub = await msg.sendPublic(alice, spaceHex, 'hello public', { channelId: 0 })
  const readPub = await msg.readPublic(spaceHex, { channelId: 0 })
  assert.equal(readPub.messages[0].text, 'hello public')

  stored.length = 0
  await msg.ban(alice, spaceHex, coldkeyB.ss58Address, { active: true })
  assert.deepEqual(await msg.activeBans(spaceHex), [coldkeyB.ss58Address])
  await msg.removeMessage(alice, spaceHex, pub.id)

  const st = await msg.status(alice.ss58Address)
  assert.equal(st.caughtUp, true)
  assert.equal(st.account.usedBytes, 512)
})
