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
    async runtime([api, method], params) {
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
    transport: {
      async subscribe() {
        const events = [
          { page: { statements: stored.slice(0, 1), nextCursor: null, truncated: false } },
          { caughtUp: true },
          ...stored.slice(1).map(raw => ({ statement: raw })),
        ]
        return {
          async unsubscribe() {},
          async *[Symbol.asyncIterator]() {
            for (const ev of events) yield ev
          },
        }
      },
    },
  }

  const msg = createMessagingClient(host, { publicKeyFromSs58, ss58FromPublic })

  // 1. Cross-scheme sr25519 -> ed25519 proxy DM roundtrip + self-DM isolation
  await msg.sendDm(alice, coldkeyB.ss58Address, 'hello offline coldkey')
  await msg.sendDm(alice, alice.ss58Address, 'private self note')
  const inbox = await msg.readInbox(proxyB)
  assert.deepEqual(inbox.messages.map(m => m.text), ['hello offline coldkey'])

  await msg.sendDm(proxyB, alice.ss58Address, 'reply from proxy', { author: coldkeyB.ss58Address })
  const thread = await msg.readDm(alice, coldkeyB.ss58Address)
  assert.deepEqual(
    new Set(thread.messages.map(m => m.text)),
    new Set(['hello offline coldkey', 'reply from proxy']),
  )
  const selfThread = await msg.readDm(alice, alice.ss58Address)
  assert.deepEqual(selfThread.messages.map(m => m.text), ['private self note'])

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

  // 3. Public message + reply/binary envelope, moderation, and status
  stored.length = 0
  const pub = await msg.sendPublic(alice, spaceHex, 'hello public', { channelId: 0 })
  await msg.sendPublic(alice, spaceHex, 'reply text', {
    channelId: 0,
    replyTo: pub.id,
    meta: { tag: 'release' },
  })
  const binBytes = new Uint8Array([0xff, 0xfe, 0x01, 0x02])
  await msg.sendPublic(alice, spaceHex, binBytes, { channelId: 0, meta: { bin: true } })
  const readPub = await msg.readPublic(spaceHex, { channelId: 0 })
  assert.equal(readPub.messages[0].text, 'hello public')
  assert.equal(readPub.messages[1].text, 'reply text')
  assert.equal(readPub.messages[1].replyTo, pub.id)
  assert.deepEqual(readPub.messages[1].meta, { tag: 'release' })
  assert.deepEqual(readPub.messages[2].data, binBytes)
  assert.equal(readPub.messages[2].text, null)
  assert.deepEqual(readPub.messages[2].meta, { bin: true })
  await assert.rejects(() => msg.sendPublic(alice, spaceHex, { bad: 1 }), /string or Uint8Array/)

  // 4. Encrypted self-sync groups, replaceable profiles, and conversation list
  stored.length = 0
  await msg.saveGroups(alice, { ops: group.groupKey })
  assert.deepEqual(await msg.loadGroups(alice), { ops: group.groupKey })
  assert.deepEqual(await msg.loadGroups(proxyB), {})

  stored.length = 0
  await msg.setProfile(alice, { name: 'Alice', bio: 'SN1 operator' })
  await msg.setProfile(coldkeyB, { name: 'Impostor' })
  assert.deepEqual(await msg.getProfile(alice.ss58Address), { name: 'Alice', bio: 'SN1 operator' })

  stored.length = 0
  await msg.sendPublic(alice, spaceHex, '{"_samp":1,"kind":"delete","meta":{"target":"0x' + '11'.repeat(32) + '"}}', { channelId: 0 })
  const delPage = await msg.readPublic(spaceHex, { channelId: 0 })
  assert.equal(delPage.messages[0].kind, 'delete')
  assert.equal(delPage.messages[0].text, null)

  stored.length = 0
  await msg.sendDm(alice, coldkeyB.ss58Address, 'dm conv check')
  const convs = await msg.listConversations(proxyB)
  assert.equal(convs.length, 1)
  assert.equal(convs[0].peer, alice.ss58Address)
  assert.equal(convs[0].lastMessage.text, 'dm conv check')

  stored.length = 0
  await msg.ban(alice, spaceHex, coldkeyB.ss58Address, { active: true })
  assert.deepEqual(await msg.activeBans(spaceHex), [coldkeyB.ss58Address])
  await msg.removeMessage(alice, spaceHex, pub.id)

  const st = await msg.status(alice.ss58Address)
  assert.equal(st.caughtUp, true)
  assert.equal(st.account.usedBytes, 512)
})
