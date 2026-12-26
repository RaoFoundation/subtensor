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
        return params[0] === params[1] || (params[0] === coldkeyB.ss58Address && params[1] === proxyB.ss58Address)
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

  // 4. Replaceable private records and envelope delete kind
  stored.length = 0
  const recTopic = '0x' + 'ee'.repeat(32)
  await msg.putRecord(alice, recTopic, 'card', JSON.stringify({ name: 'Alice' }))
  await msg.putRecord(coldkeyB, recTopic, 'card', JSON.stringify({ name: 'Impostor' }))
  const recs = await msg.readRecords(recTopic, { authors: [alice.ss58Address], slot: 'card' })
  assert.equal(recs.length, 1)
  assert.deepEqual(recs[0].json, { name: 'Alice' })

  stored.length = 0
  await msg.sendPublic(alice, spaceHex, '{"_samp":1,"kind":"delete","meta":{"target":"0x' + '11'.repeat(32) + '"}}', { channelId: 0 })
  const delPage = await msg.readPublic(spaceHex, { channelId: 0 })
  assert.equal(delPage.messages[0].kind, 'delete')
  assert.equal(delPage.messages[0].text, null)

  stored.length = 0
  await msg.ban(alice, spaceHex, coldkeyB.ss58Address, { active: true })
  assert.deepEqual(await msg.activeBans(spaceHex), [coldkeyB.ss58Address])
  await msg.removeMessage(alice, spaceHex, pub.id)

  const st = await msg.status(alice.ss58Address)
  assert.equal(st.caughtUp, true)
  assert.equal(st.account.usedBytes, 512)
})

function createMockFeedHost(genesis, spacesList, proxies = new Map(), canSignMap = new Map(), opts = {}) {
  const maxKeys = opts.maxKeys ?? 1024
  const defaultLimit = opts.defaultLimit ?? 100
  const subs = []
  let refuseCount = 0
  let refuseError = null
  let refusePredicate = null
  const stored = [] // { raw, scopeKey, authorHex, timeMs, id }

  const keyForScope = sc =>
    sc.kind === 'public' ? `p:${sc.space}:${sc.channelId}` : sc.kind === 'moderation' ? `m:${sc.space}` : `r:${sc.topic}`

  const activeKeyCount = () => subs.reduce((sum, s) => sum + (s.closed ? 0 : s.keyCount), 0)

  const matchesFilter = (item, filter) => {
    if (filter.since !== undefined && item.timeMs < filter.since) return false
    if (filter.before !== undefined) {
      const [bt, bid] = filter.before
      if (item.timeMs > bt || (item.timeMs === bt && item.id >= bid)) return false
    }
    if (filter.authors && !filter.authors.includes(item.authorHex)) return false
    if (filter.scopes) {
      const want = new Set(filter.scopes.map(keyForScope))
      if (!want.has(item.scopeKey)) return false
    }
    return true
  }

  const readMatching = filter => {
    const cap = Math.max(1, Math.min(500, filter.limit ?? defaultLimit))
    const matched = stored
      .filter(it => matchesFilter(it, filter))
      .sort((a, b) => (b.timeMs !== a.timeMs ? b.timeMs - a.timeMs : b.id.localeCompare(a.id)))
    const pageItems = matched.slice(0, cap)
    const truncated = matched.length > cap
    const last = pageItems[pageItems.length - 1]
    return {
      statements: pageItems.map(it => it.raw),
      nextCursor: truncated && last ? [last.timeMs, last.id] : null,
      truncated,
    }
  }

  const host = {
    subs,
    stored,
    setRefusal(count, err, predicate = null) {
      refuseCount = count
      refuseError = err
      refusePredicate = predicate
    },
    pushRaw(raw) {
      const ver = sdk.messagingCall('statement.verify', { genesis, raw })
      const sc = ver.scope
      const item = {
        raw,
        scopeKey: keyForScope(sc),
        authorHex: String(ver.author),
        timeMs: Number(ver.time),
        id: String(ver.hash),
      }
      stored.push(item)
      for (const s of [...subs]) {
        if (!s.closed && matchesFilter(item, { ...s.filter, before: undefined })) {
          s.push({ statement: raw })
        }
      }
    },
    closeAllStreams() {
      for (const s of [...subs]) s.close()
    },
    async genesisHash() {
      return genesis
    },
    async query(pallet, item, params) {
      if (pallet === 'Proxy' && item === 'Proxies') {
        return [proxies.get(params[0]) ?? [], 0]
      }
      return [[], 0]
    },
    async runtime([api, method], params) {
      if (api === 'MessagingRuntimeApi' && method === 'messaging_spaces') return spacesList
      if (api === 'MessagingRuntimeApi' && method === 'messaging_can_sign') {
        return canSignMap.get(`${params[0]}:${params[1]}`) ?? (params[0] === params[1])
      }
      return false
    },
    async rpc(method, params) {
      if (method === 'statement_submit') {
        host.pushRaw(params[0])
        return 'new'
      }
      if (method === 'statement_read') {
        return readMatching(params[0])
      }
      throw new Error(`unexpected rpc ${method}`)
    },
    transport: {
      async subscribe(_method, params, _unsub, subOpts) {
        const filter = params[0]
        if (refuseCount > 0 && (!refusePredicate || refusePredicate(filter))) {
          refuseCount -= 1
          throw refuseError
        }
        const keyCount = filter.scopes ? new Set(filter.scopes.map(keyForScope)).size : (filter.authors?.length ?? 0)
        if (activeKeyCount() + keyCount > maxKeys) {
          throw Object.assign(new Error('too many indexed subscription scopes/authors on this connection'), { code: -32000 })
        }
        const queue = [
          { page: readMatching(filter) },
          { caughtUp: true },
        ]
        const waiters = []
        const rec = {
          filter,
          keyCount,
          closed: false,
          push(ev) {
            if (rec.closed) return
            const w = waiters.shift()
            if (w) w({ value: ev, done: false })
            else queue.push(ev)
          },
          close() {
            if (rec.closed) return
            rec.closed = true
            while (waiters.length > 0) waiters.shift()({ value: undefined, done: true })
          },
        }
        subOpts?.signal?.addEventListener('abort', () => rec.close(), { once: true })
        subs.push(rec)
        return {
          async unsubscribe() {
            rec.close()
          },
          [Symbol.asyncIterator]() {
            return {
              next() {
                if (queue.length > 0) return Promise.resolve({ value: queue.shift(), done: false })
                if (rec.closed) return Promise.resolve({ value: undefined, done: true })
                return new Promise(resolve => waiters.push(resolve))
              },
              async return() {
                rec.close()
                return { value: undefined, done: true }
              },
            }
          },
        }
      },
    },
  }
  return host
}

test('TS messaging: openFeed multiplexes public, group, inbox, and outgoing DMs in 2 subscriptions', async () => {
  const genesis = '0x' + '22'.repeat(32)
  const spaceA = '0x' + 'a1'.repeat(32)
  const spaceB = '0x' + 'b2'.repeat(32)
  const alice = makeSeedKey(11, CRYPTO_SR25519)
  const bob = makeSeedKey(12, CRYPTO_SR25519)
  const carol = makeSeedKey(13, CRYPTO_SR25519)

  const host = createMockFeedHost(genesis, [
    { netuid: 1, id: spaceA, owner: alice.ss58Address, channels: [{ id: 0, name: 'general', post: 'Staked' }], moderators: [] },
    { netuid: 2, id: spaceB, owner: bob.ss58Address, channels: [{ id: 0, name: 'general', post: 'Staked' }, { id: 1, name: 'dev', post: 'Staked' }], moderators: [] },
  ])
  const msg = createMessagingClient(host, { publicKeyFromSs58, ss58FromPublic })
  const group = await msg.createGroup()

  const feed = await msg.openFeed(
    [
      { kind: 'public', space: 1, channelId: 0 },
      { kind: 'public', space: 2, channelId: 1 },
      { kind: 'group', groupKey: group.groupKey },
      { kind: 'inbox' },
      { kind: 'dm', peer: bob.ss58Address },
    ],
    { signer: alice },
  )

  // Exactly 2 node subscriptions: Stream A (public + group + inbox) and Stream B (bob DM topic, authors=[alice])
  assert.equal(host.subs.length, 2)
  const generalSub = host.subs.find(s => !s.filter.authors)
  const outgoingSub = host.subs.find(s => Array.isArray(s.filter.authors))
  assert.ok(generalSub)
  assert.ok(outgoingSub)
  assert.equal(generalSub.filter.scopes.length, 4) // 2 public + 1 group + 1 inbox
  assert.equal(outgoingSub.filter.scopes.length, 1) // bob DM topic
  assert.equal(outgoingSub.filter.authors.length, 1)

  const received = []
  const reader = (async () => {
    for await (const ev of feed) {
      if (ev.kind === 'message') received.push(ev)
      if (received.length === 5) break
    }
  })()

  await msg.sendPublic(alice, spaceA, 'pub-a', { channelId: 0 })
  await msg.sendPublic(bob, spaceB, 'pub-b', { channelId: 1 })
  await msg.sendGroup(bob, group.groupKey, 'grp-msg')
  await msg.sendDm(carol, alice.ss58Address, 'dm-from-carol') // arrives via inbox
  await msg.sendDm(alice, bob.ss58Address, 'dm-to-bob-other-device') // arrives via Stream B

  await reader
  assert.equal(received.length, 5)
  assert.deepEqual(received[0].conversation, { kind: 'public', spaceId: spaceA, channelId: 0 })
  assert.equal(received[0].message.text, 'pub-a')
  assert.deepEqual(received[1].conversation, { kind: 'public', spaceId: spaceB, channelId: 1 })
  assert.equal(received[1].message.text, 'pub-b')
  assert.deepEqual(received[2].conversation, { kind: 'group', groupKey: group.groupKey, topic: group.topic })
  assert.equal(received[2].message.text, 'grp-msg')
  assert.equal(received[3].conversation.kind, 'dm')
  assert.equal(received[3].conversation.peer, carol.ss58Address)
  assert.equal(received[3].message.text, 'dm-from-carol')
  assert.equal(received[4].conversation.kind, 'dm')
  assert.equal(received[4].conversation.peer, bob.ss58Address)
  assert.equal(received[4].message.text, 'dm-to-bob-other-device')
  assert.ok(host.subs.every(s => s.closed))
})

test('TS messaging: accounts sharing one delegate keep separate threads and records', async () => {
  const genesis = '0x' + '55'.repeat(32)
  const [alice, bob, carol, delegate] = [41, 42, 43, 44].map(seed => makeSeedKey(seed, CRYPTO_SR25519))
  const delegating = [bob, carol].map(kp => kp.ss58Address)
  const host = createMockFeedHost(
    genesis,
    [],
    new Map(delegating.map(a => [a, [{ delegate: delegate.ss58Address, proxy_type: 'Messaging', delay: 0 }]])),
    new Map(delegating.map(a => [`${a}:${delegate.ss58Address}`, true])),
  )
  const msg = createMessagingClient(host, { publicKeyFromSs58, ss58FromPublic })
  const since = Date.now() - 1_000
  await msg.sendDm(alice, bob.ss58Address, 'to-bob')
  await msg.sendDm(alice, carol.ss58Address, 'to-carol')
  await msg.sendDm(delegate, alice.ss58Address, 'from-bob', { author: bob.ss58Address })
  await msg.sendDm(delegate, carol.ss58Address, 'bob-to-carol', { author: bob.ss58Address })

  const texts = page => page.messages.map(m => m.text).sort()
  assert.deepEqual(texts(await msg.readDm(alice, bob.ss58Address)), ['from-bob', 'to-bob'])
  assert.deepEqual(texts(await msg.readDm(alice, carol.ss58Address)), ['to-carol'])
  assert.deepEqual(texts(await msg.readDm(delegate, alice.ss58Address, { author: carol.ss58Address })), ['to-carol'])

  const dms = (...peers) => peers.map(peer => ({ kind: 'dm', peer: peer.ss58Address }))
  const feedTexts = async (signer, targets, options = {}) => {
    const feed = await msg.openFeed(targets, { signer, since, ...options })
    const seen = []
    for await (const ev of feed) {
      if (ev.kind === 'message') seen.push(`${ev.conversation.peer}:${ev.message.text}`)
      if (ev.kind === 'caughtUp' && ev.caughtUp) break
    }
    return seen.sort()
  }
  assert.deepEqual(
    await feedTexts(alice, dms(bob, carol)),
    [`${bob.ss58Address}:from-bob`, `${bob.ss58Address}:to-bob`, `${carol.ss58Address}:to-carol`].sort(),
  )
  assert.deepEqual(
    await feedTexts(delegate, dms(alice, carol), { author: bob.ss58Address }),
    [`${alice.ss58Address}:from-bob`, `${alice.ss58Address}:to-bob`, `${carol.ss58Address}:bob-to-carol`].sort(),
  )
  assert.deepEqual(
    await feedTexts(delegate, [{ kind: 'inbox' }], { author: bob.ss58Address }),
    [`${alice.ss58Address}:to-bob`, `${carol.ss58Address}:bob-to-carol`].sort(),
  )

  const topic = '0x' + 'ee'.repeat(32)
  await msg.putRecord(alice, topic, 'card', 'alice')
  await msg.putRecord(alice, topic, 'other', 'alice')
  await msg.putRecord(bob, topic, 'card', 'bob')
  const cards = await msg.readRecords(topic, { slot: 'card', limit: 2 })
  assert.deepEqual(cards.map(r => r.text).sort(), ['alice', 'bob'])
})

test('TS messaging: openFeed keeps chunks stable, enforces 1024 cap, and does not lose messages on swap', async () => {
  const genesis = '0x' + '33'.repeat(32)
  const spaceA = '0x' + 'c3'.repeat(32)
  const alice = makeSeedKey(21, CRYPTO_SR25519)
  const bob = makeSeedKey(22, CRYPTO_SR25519)
  const host = createMockFeedHost(genesis, [])
  const msg = createMessagingClient(host, { publicKeyFromSs58, ss58FromPublic })
  const group = await msg.createGroup()

  // 511 channels + 1 group = 512 scopes in chunk 0
  const targets512 = [
    ...Array.from({ length: 511 }, (_, i) => ({ kind: 'public', space: spaceA, channelId: i })),
    { kind: 'group', groupKey: group.groupKey },
  ]
  const feed = await msg.openFeed(targets512, { signer: alice })
  assert.equal(host.subs.length, 1)
  assert.equal(host.subs[0].filter.scopes.length, 512)

  // Adding a 512th public channel keeps chunk 0 (511 public + 1 group) untouched!
  await feed.add({ kind: 'public', space: spaceA, channelId: 511 })
  assert.equal(host.subs.length, 2)
  assert.equal(host.subs[0].closed, false)
  assert.equal(host.subs[1].filter.scopes.length, 1)

  // Exceeding 1,024 total scopes rejects before mutating state
  const tooMany = Array.from({ length: 600 }, (_, i) => ({ kind: 'public', space: spaceA, channelId: 1000 + i }))
  await assert.rejects(() => feed.add(tooMany), /scope limit/)
  assert.equal(host.subs.filter(s => !s.closed).length, 2)

  // Adding a DM peer opens Stream B without touching chunk 0, and messages sent right before swap are preserved
  const beforeSwap = await msg.sendPublic(alice, spaceA, 'during-swap', { channelId: 511 })
  await feed.add({ kind: 'dm', peer: bob.ss58Address })
  assert.equal(host.subs[0].closed, false)

  // Removing channel 511 filters out subsequent messages immediately
  await feed.remove({ kind: 'public', space: spaceA, channelId: 511 })
  await msg.sendPublic(alice, spaceA, 'ignored-after-remove', { channelId: 511 })
  await msg.sendPublic(alice, spaceA, 'kept-ch-0', { channelId: 0 })

  const texts = []
  for await (const ev of feed) {
    if (ev.kind === 'message') {
      texts.push(ev.message.text)
      if (ev.message.text === 'kept-ch-0') break
    }
  }
  assert.ok(texts.includes('kept-ch-0'))
  assert.ok(!texts.includes('ignored-after-remove'))
  assert.ok(beforeSwap.id)
  assert.ok(host.subs.every(s => s.closed))
})

test('TS messaging: openFeed handles per-stream cursors, replay > 100, failed add rollback, and clean exit on close', async () => {
  const genesis = '0x' + '44'.repeat(32)
  const spaceA = '0x' + 'd4'.repeat(32)
  const alice = makeSeedKey(31, CRYPTO_SR25519)
  const bob = makeSeedKey(32, CRYPTO_SR25519)
  const host = createMockFeedHost(genesis, [], new Map(), new Map(), { defaultLimit: 100 })
  const msg = createMessagingClient(host, { publicKeyFromSs58, ss58FromPublic })

  // 1. Replay over 100 messages with explicit `since` paginates instead of truncating at 100
  const baseT = Date.now() - 500_000
  for (let i = 0; i < 120; i++) {
    await msg.sendPublic(alice, spaceA, `hist-${i}`, { channelId: 0, timeMs: baseT + i * 100 })
  }
  const replayFeed = await msg.openFeed([{ kind: 'public', space: spaceA, channelId: 0 }], { since: baseT })
  const replayed = []
  for await (const ev of replayFeed) {
    if (ev.kind === 'message') replayed.push(ev.message.text)
    if (ev.kind === 'caughtUp' && ev.caughtUp) break
  }
  assert.equal(replayed.length, 120)
  assert.equal(replayed[0], 'hist-0')
  assert.equal(replayed[119], 'hist-119')

  // 2. Per-worker cursor: Stream A down while Stream B advances does NOT lose Stream A messages
  const host2 = createMockFeedHost(genesis, [])
  const msg2 = createMessagingClient(host2, { publicKeyFromSs58, ss58FromPublic })
  const t0 = Date.now() - 300_000
  const feed2 = await msg2.openFeed(
    [
      { kind: 'public', space: spaceA, channelId: 0 },
      { kind: 'dm', peer: bob.ss58Address },
    ],
    { signer: alice, since: t0 },
  )
  const generalSub = host2.subs.find(s => !s.filter.authors)
  await msg2.sendPublic(alice, spaceA, 'a-before-drop', { channelId: 0, timeMs: t0 + 1_000 })
  // Simulate Stream A disconnecting while Stream B advances 200 seconds ahead
  generalSub.close()
  await msg2.sendPublic(alice, spaceA, 'a-during-drop', { channelId: 0, timeMs: t0 + 5_000 })
  await msg2.sendDm(alice, bob.ss58Address, 'b-far-ahead', { timeMs: t0 + 250_000 })

  const seen2 = new Set()
  for await (const ev of feed2) {
    if (ev.kind === 'message') {
      seen2.add(ev.message.text)
      if (seen2.has('a-during-drop') && seen2.has('b-far-ahead')) break
    }
  }
  assert.ok(seen2.has('a-before-drop'))
  assert.ok(seen2.has('a-during-drop'))
  assert.ok(seen2.has('b-far-ahead'))
  assert.ok(host2.subs.length > 2 && host2.subs.every(s => s.filter.since >= t0)) // reconnect never reads before `since`

  // 3. Failed `add` (permanent -32603) preserves existing working feed and rejects `add`
  const host3 = createMockFeedHost(genesis, [])
  const msg3 = createMessagingClient(host3, { publicKeyFromSs58, ss58FromPublic })
  const feed3 = await msg3.openFeed([{ kind: 'public', space: spaceA, channelId: 0 }])
  const origSub = host3.subs[0]
  const dbErr = Object.assign(new Error('db scan failed'), { code: -32603 })
  host3.setRefusal(1, dbErr)
  await assert.rejects(() => feed3.add({ kind: 'public', space: spaceA, channelId: 1 }), /db scan failed/)
  assert.equal(origSub.closed, false) // original subscription stayed alive!
  await msg3.sendPublic(alice, spaceA, 'still-alive-after-failed-add', { channelId: 0 })
  let gotAlive = false
  for await (const ev of feed3) {
    if (ev.kind === 'message' && ev.message.text === 'still-alive-after-failed-add') {
      gotAlive = true
      break
    }
  }
  assert.ok(gotAlive)

  // 4. -32000 refusal reports retrying: true (and isolates throwing onError), permanent error ends feed cleanly
  const host4 = createMockFeedHost(genesis, [])
  const msg4 = createMessagingClient(host4, { publicKeyFromSs58, ss58FromPublic })
  const capErr = Object.assign(new Error('too many active statement subscriptions on this connection'), { code: -32000 })
  host4.setRefusal(1, capErr)
  const feed4 = await msg4.openFeed([{ kind: 'public', space: spaceA, channelId: 0 }], {
    onError: () => {
      throw new Error('caller callback boom')
    },
  })
  const iter4 = feed4[Symbol.asyncIterator]()
  const ev1 = await iter4.next()
  assert.equal(ev1.value.kind, 'error')
  assert.equal(ev1.value.retrying, true)
  assert.equal(ev1.value.error.code, -32000)
  const ev2 = await iter4.next()
  assert.equal(ev2.value.kind, 'caughtUp')
  await feed4.close()
  await assert.rejects(() => feed4.add({ kind: 'public', space: spaceA, channelId: 1 }), /closed/)

  // Permanent error (-32602) emits error(retrying:false) and terminates for-await without hanging
  const permErr = Object.assign(new Error('invalid params'), { code: -32602 })
  host4.setRefusal(10, permErr)
  const permFeed = await msg4.openFeed([{ kind: 'public', space: spaceA, channelId: 0 }])
  const permEvents = []
  for await (const ev of permFeed) permEvents.push(ev)
  assert.equal(permEvents.length, 1)
  assert.equal(permEvents[0].kind, 'error')
  assert.equal(permEvents[0].retrying, false)
  assert.equal(permEvents[0].error.code, -32602)

  // Transport close ends feed cleanly without hanging
  const host5 = createMockFeedHost(genesis, [])
  const msg5 = createMessagingClient(host5, { publicKeyFromSs58, ss58FromPublic })
  const feed5 = await msg5.openFeed([{ kind: 'public', space: spaceA, channelId: 0 }])
  host5.setRefusal(10, new Error('transport closed'))
  host5.closeAllStreams()
  const events5 = []
  for await (const ev of feed5) events5.push(ev)
  assert.ok(events5.some(e => e.kind === 'error' && e.retrying === false && e.error.message === 'transport closed'))
})

test('TS messaging: subscription error notification isolates lagged stream and drops retired direct signers', async (t) => {
  const { JsonRpcTransport } = require('../dist/transport.js')
  const prevWs = globalThis.WebSocket
  let seq = 0
  let socketClosed = false
  let lastSocket = null
  class FakeWs {
    constructor() {
      this.readyState = 1
      this.listeners = new Map()
      lastSocket = this
      queueMicrotask(() => this.emit('open', {}))
    }
    addEventListener(ev, fn) {
      if (!this.listeners.has(ev)) this.listeners.set(ev, new Set())
      this.listeners.get(ev).add(fn)
    }
    removeEventListener(ev, fn) {
      this.listeners.get(ev)?.delete(fn)
    }
    emit(ev, payload) {
      for (const fn of this.listeners.get(ev) ?? []) fn(payload)
    }
    send(raw) {
      const msg = JSON.parse(raw)
      if (msg.method === 'statement_subscribe') {
        const subId = `sub-${++seq}`
        queueMicrotask(() => this.emit('message', { data: JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: subId }) }))
      } else if (msg.method === 'statement_unsubscribe') {
        queueMicrotask(() => this.emit('message', { data: JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: true }) }))
      }
    }
    close() {
      socketClosed = true
      this.readyState = 3
    }
  }
  FakeWs.OPEN = 1
  FakeWs.CLOSED = 3
  globalThis.WebSocket = FakeWs
  t.after(() => {
    globalThis.WebSocket = prevWs
  })

  const transport = new JsonRpcTransport('ws://127.0.0.1:1', [], false, {
    requestTimeoutMs: 1_000,
    maxRequestRetries: 0,
  })
  const subA = await transport.subscribe('statement_subscribe', [{}], 'statement_unsubscribe', { resubscribe: false })
  const subB = await transport.subscribe('statement_subscribe', [{}], 'statement_unsubscribe', { resubscribe: false })
  const iterA = subA[Symbol.asyncIterator]()
  const iterB = subB[Symbol.asyncIterator]()

  // Node sends jsonrpsee SubscriptionCloseResponse::NotifErr (`params.error` bare string, no `result`).
  lastSocket.emit('message', {
    data: JSON.stringify({
      jsonrpc: '2.0',
      method: 'statement_subscription',
      params: { subscription: 'sub-1', error: 'statement subscription lagged' },
    }),
  })
  lastSocket.emit('message', {
    data: JSON.stringify({
      jsonrpc: '2.0',
      method: 'statement_subscription',
      params: { subscription: 'sub-2', result: { caughtUp: true } },
    }),
  })
  await assert.rejects(() => iterA.next(), err => /statement subscription lagged/.test(err.message))
  const nextB = await iterB.next()
  assert.deepEqual(nextB.value, { caughtUp: true })
  assert.equal(socketClosed, false)
  await transport.close()

  // Retired direct signer (`messaging_can_sign(alice, alice) === false`) is rejected on both readPublic and openFeed.
  const genesis = '0x' + '11'.repeat(32)
  const spaceHex = '0x' + 'aa'.repeat(32)
  const alice = makeSeedKey(1, CRYPTO_SR25519)
  const bob = makeSeedKey(2, CRYPTO_SR25519)
  const host = createMockFeedHost(
    genesis,
    [{ netuid: 1, id: spaceHex, owner: alice.ss58Address, channels: [{ id: 0, name: 'general', post: 'Staked' }], moderators: [] }],
    new Map(),
    new Map([[`${alice.ss58Address}:${alice.ss58Address}`, false]]),
  )
  const msg = createMessagingClient(host, { publicKeyFromSs58, ss58FromPublic })
  await msg.sendPublic(alice, spaceHex, 'forged by retired classical key')
  await msg.sendPublic(bob, spaceHex, 'valid active key')
  const page = await msg.readPublic(spaceHex)
  assert.deepEqual(page.messages.map(m => m.text), ['valid active key'])

  const feed = await msg.openFeed([{ kind: 'public', space: spaceHex, channelId: 0 }])
  const seenFeed = []
  for await (const ev of feed) {
    if (ev.kind === 'message') seenFeed.push(ev.message.text)
    if (ev.kind === 'caughtUp') break
  }
  await feed.close()
  assert.deepEqual(seenFeed, ['valid active key'])
})
