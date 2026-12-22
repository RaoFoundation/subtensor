'use strict'

const test = require('node:test')
const assert = require('node:assert/strict')
const bt = require('..')

test('public signing and universal zero-setup DMs across all sr25519/ed25519 pairs', () => {
  const genesis = '0x' + '33'.repeat(32)
  const srA = bt.Keypair.fromUri('//Alice', bt.CRYPTO_SR25519)
  const srB = bt.Keypair.fromUri('//Bob', bt.CRYPTO_SR25519)
  const edA = bt.Keypair.fromUri('//Charlie', bt.CRYPTO_ED25519)
  const edB = bt.Keypair.fromUri('//Dave', bt.CRYPTO_ED25519)
  const outsider = bt.Keypair.fromUri('//Eve', bt.CRYPTO_SR25519)
  const nowMs = Date.now()

  // Direct ed25519 public message signing and verification
  const spaceHex = '0x' + 'aa'.repeat(32)
  const edPub = bt.messagingCall(
    'public.build_message',
    {
      genesis,
      space: spaceHex,
      channelId: 0,
      timeMs: nowMs,
      data: '0x' + Buffer.from('ed25519-ok').toString('hex'),
    },
    edA,
  )
  const openedEd = bt.messagingCall('public.open_message', {
    genesis,
    raw: edPub.raw,
    space: spaceHex,
    channelId: 0,
  })
  assert.equal(Buffer.from(openedEd.data.slice(2), 'hex').toString('utf8'), 'ed25519-ok')

  // Universal DMs across all 4 combinations
  for (const [sender, recipient] of [[srA, srB], [srA, edB], [edA, srB], [edA, edB]]) {
    const recipHex = '0x' + recipient.publicKey.toString('hex')
    const dm = bt.messagingCall(
      'dm.build_message',
      {
        genesis,
        recipient: recipHex,
        timeMs: nowMs + 1,
        data: '0x' + Buffer.from('universal-dm').toString('hex'),
      },
      sender,
    )
    const openedIn = bt.messagingCall('dm.open_message', { genesis, raw: dm.raw }, recipient)
    assert.equal(Buffer.from(openedIn.data.slice(2), 'hex').toString('utf8'), 'universal-dm')

    const openedOut = bt.messagingCall('dm.open_message', { genesis, raw: dm.raw, recipient: recipHex }, sender)
    assert.equal(Buffer.from(openedOut.data.slice(2), 'hex').toString('utf8'), 'universal-dm')

    assert.throws(
      () => bt.messagingCall('dm.open_message', { genesis, raw: dm.raw }, outsider),
      bt.MessagingError,
    )
  }
})

test('filterAuthors, until upper bound, foldActiveBans, proxy signing, and status RPC', async () => {
  const genesis = '0x' + '44'.repeat(32)
  const alice = bt.Keypair.fromUri('//Alice', bt.CRYPTO_SR25519)
  const proxy = bt.Keypair.fromUri('//Bob', bt.CRYPTO_SR25519)
  const aliceHex = '0x' + alice.publicKey.toString('hex')
  const spaceHex = '0x' + 'cc'.repeat(32)

  const msg = bt.messagingCall(
    'public.build_message',
    {
      genesis,
      author: aliceHex,
      space: spaceHex,
      channelId: 2,
      timeMs: 1500,
      data: '0x' + Buffer.from('proxied-feed').toString('hex'),
    },
    proxy,
  )

  const executed = []
  const host = {
    genesisHash: async () => genesis,
    rpc: async (method) => {
      if (method === 'statement_status') {
        return {
          archive: true,
          retentionMs: 2592000000,
          maxStoreBytes: 16000000000,
          globalBytes: 512,
          diskHorizonMs: 0,
          caughtUp: true,
          account: { usedBytes: 100, budgetBytes: 1000, remainingBytes: 900, tokenBucketBytes: 1000 },
        }
      }
      if (method === 'statement_read') {
        return { statements: [msg.raw], nextCursor: null, truncated: false }
      }
      if (method === 'statement_submit') {
        return 'new'
      }
      throw new Error(`unexpected rpc ${method}`)
    },
    query: async () => [[], 0n],
    runtime: async (_api, method) => {
      if (method === 'messaging_can_sign') return true
      return [
        {
          netuid: null,
          id: spaceHex,
          owner: null,
          channels: [
            { id: 0, name: 'general', post: 'Staked' },
            { id: 2, name: 'dev', post: 'Staked' },
          ],
          moderators: [],
        },
      ]
    },
    execute: async (intent) => {
      executed.push(intent)
      return { success: true }
    },
    transport: { subscribe: async () => { throw new Error('unused') } },
  }
  const client = bt.createMessagingClient(host, {
    publicKeyFromSs58: bt.publicKeyFromSs58,
    ss58FromPublic: bt.ss58FromPublic,
  })

  await client.addProxy(alice, proxy.ss58Address)
  assert.deepEqual(executed[0], {
    op: 'add_proxy',
    delegate_ss58: proxy.ss58Address,
    proxy_type: 'Messaging',
    delay: 0,
  })

  assert.deepEqual(client.filterAuthors(aliceHex, { since: 100, until: 200, limit: 10 }), {
    type: 'authors',
    authors: [aliceHex],
    since: 100,
    before: [201, '0x' + '00'.repeat(32)],
    limit: 10,
  })

  const st = await client.status(aliceHex)
  assert.equal(st.archive, true)
  assert.equal(st.account.remainingBytes, 900)

  const page = await client.readByAuthor(aliceHex, { since: 1000, until: 2000 })
  assert.equal(page.messages.length, 1)
  assert.equal(page.messages[0].text, 'proxied-feed')
  assert.equal(page.messages[0].author, alice.ss58Address)
  assert.equal(page.messages[0].spaceId, spaceHex)
  assert.equal(page.messages[0].channelId, 2)

  const whole = await client.readPublic(null, { channelId: null })
  assert.equal(whole.messages.length, 1)
  assert.equal(whole.messages[0].channelId, 2)

  const fetched = await client.getPublicMessages([msg.hash])
  assert.equal(fetched.length, 1)
  assert.equal(fetched[0].id, msg.hash)
  assert.equal(fetched[0].spaceId, spaceHex)

  const sent = await client.sendPublic(proxy, null, 'hello via proxy', { author: alice.ss58Address })
  assert.equal(sent.result.ok, true)

  const bobHex = '0x' + proxy.publicKey.toString('hex')
  const bans = bt.foldActiveBans([
    { id: '0x' + '10'.repeat(32), author: aliceHex, authorHex: aliceHex, signer: aliceHex, timeMs: 10, action: { kind: 'ban', account: aliceHex, active: true } },
    { id: '0x' + '11'.repeat(32), author: aliceHex, authorHex: aliceHex, signer: aliceHex, timeMs: 20, action: { kind: 'ban', account: aliceHex, active: false } },
    { id: '0x' + '12'.repeat(32), author: aliceHex, authorHex: aliceHex, signer: aliceHex, timeMs: 30, action: { kind: 'ban', account: bobHex, active: true } },
  ])
  assert.deepEqual(bans, [bobHex])
})

test('automatic ProxyType::Messaging encryption key resolution for sr25519 <-> ed25519 proxy DMs', async () => {
  const genesis = '0x' + '55'.repeat(32)
  const alice = bt.Keypair.fromUri('//Alice', bt.CRYPTO_SR25519)
  const coldkeyB = bt.Keypair.fromUri('//Bob', bt.CRYPTO_SR25519)
  const proxyB = bt.Keypair.fromUri('//Charlie', bt.CRYPTO_ED25519)

  const stored = []
  const host = {
    genesisHash: async () => genesis,
    rpc: async (method, params) => {
      if (method === 'statement_submit') {
        stored.push(params[0])
        return 'new'
      }
      if (method === 'statement_read') {
        return { statements: [...stored], nextCursor: null, truncated: false }
      }
      throw new Error(`unexpected rpc ${method}`)
    },
    query: async (pallet, item, params) => {
      if (pallet === 'Proxy' && item === 'Proxies' && params[0] === coldkeyB.ss58Address) {
        return [[{ delegate: proxyB.ss58Address, proxy_type: 'Messaging', delay: 0 }], 0n]
      }
      return [[], 0n]
    },
    runtime: async (_api, method, params) => {
      if (method === 'messaging_can_sign') {
        return params[0] === coldkeyB.ss58Address && params[1] === proxyB.ss58Address
      }
      return []
    },
    execute: async () => ({ success: true }),
    transport: { subscribe: async () => { throw new Error('unused') } },
  }
  const client = bt.createMessagingClient(host, {
    publicKeyFromSs58: bt.publicKeyFromSs58,
    ss58FromPublic: bt.ss58FromPublic,
  })

  await client.sendDm(alice, coldkeyB.ss58Address, 'hello offline coldkey')
  const inbox = await client.readInbox(proxyB)
  assert.equal(inbox.messages.length, 1)
  assert.equal(inbox.messages[0].text, 'hello offline coldkey')
  assert.equal(inbox.messages[0].author, alice.ss58Address)

  await client.sendDm(proxyB, alice.ss58Address, 'reply from ed25519 proxy', { author: coldkeyB.ss58Address })
  const thread = await client.readDm(alice, coldkeyB.ss58Address)
  assert.deepEqual(
    new Set(thread.messages.map(m => m.text)),
    new Set(['hello offline coldkey', 'reply from ed25519 proxy']),
  )
})
