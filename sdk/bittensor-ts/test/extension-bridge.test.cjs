const test = require('node:test')
const assert = require('node:assert/strict')
const { once } = require('node:events')
const { WebSocket } = require('ws')
const { BridgeServer, BridgeClient, connectBridgeSigner } = require('../dist/extension-bridge')
const { manualClock, isSettled } = require('./manual-clock.cjs')

async function browser(server, handler = () => ({ accounts: [] })) {
  const socket = new WebSocket(server.wsUrl, { origin: new URL(server.httpUrl).origin })
  await once(socket, 'open')
  socket.send(JSON.stringify({ role: 'bridge', session: server.sessionId }))
  socket.on('message', async raw => {
    const message = JSON.parse(raw)
    const result = await handler(message)
    if (result !== undefined && socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify({ id: message.id, result }))
  })
  socket.ping()
  await once(socket, 'pong') // By now the server has handled the message above.
  await server.waitUntilReady(1000)
  return socket
}

test('extension bridge serves shared UI and authenticates clients before forwarding', async () => {
  const server = new BridgeServer({ port: 0 })
  await server.start()
  const client = new BridgeClient(server.wsUrl, server.clientToken)
  let page
  try {
    const response = await fetch(server.browserUrl)
    assert.equal(response.status, 200)
    const html = await response.text()
    const policy = response.headers.get('content-security-policy')
    const script = html.match(/<script type="module">([\s\S]+?)<\/script>/)[1]
    const digest = require('node:crypto').createHash('sha256').update(script).digest('base64')
    assert.ok(policy.includes(`script-src 'self' 'sha256-${digest}'`))
    assert.ok(policy.includes(`connect-src ${server.wsUrl};`))
    assert.doesNotMatch(html + policy, /esm\.sh/)
    assert.match(script, /from "\/extension-dapp\.js"/)
    const module = await fetch(new URL('/extension-dapp.js', server.browserUrl))
    assert.equal(module.status, 200)
    assert.match(module.headers.get('content-type'), /javascript/)
    assert.match(await module.text(), /web3FromAddress/)
    const bad = new BridgeClient(server.wsUrl, 'incorrect-token')
    await assert.rejects(bad.connect(), /rejected the client token/)
    await bad.close()
    page = await browser(server, message => {
      assert.equal(message.method, 'accounts.list')
      return { accounts: [{ address: 'account', type: 'sr25519', meta: { name: 'Alice', source: 'test-wallet' } }] }
    })
    assert.deepEqual(await client.listAccounts(), [{ address: 'account', type: 'sr25519', name: 'Alice', source: 'test-wallet', genesisHash: undefined }])
    const status = await client.request('bridge.status')
    assert.equal(status.browser_connected, true)
    assert.equal(status.account_count, 1)
  } finally { await client.close(); page?.terminate(); await server.stop() }
})

test('extension bridge rejects foreign origins and stale browser capabilities', async () => {
  const server = new BridgeServer({ port: 0 })
  await server.start()
  try {
    const foreign = new WebSocket(server.wsUrl, { origin: 'https://attacker.example' })
    await assert.rejects(once(foreign, 'open'), /403/)
    const stale = new WebSocket(server.wsUrl, { origin: new URL(server.httpUrl).origin })
    await once(stale, 'open')
    stale.send(JSON.stringify({ role: 'bridge', session: 'old-session' }))
    const [code] = await once(stale, 'close')
    assert.equal(code, 1008)
    assert.equal(server.browserConnected, false)
  } finally { await server.stop() }
})

test('concurrent bridge requests get unique browser IDs; replacing tab rejects only old requests', async t => {
  const server = new BridgeServer({ port: 0, requestTimeoutMs: 2000 })
  await server.start()
  const one = new BridgeClient(server.wsUrl, server.clientToken)
  const two = new BridgeClient(server.wsUrl, server.clientToken)
  let page, replacement
  const ids = new Set()
  try {
    page = await browser(server, message => { ids.add(message.id); return { signature: message.params.data } })
    const clock = manualClock(t) // Never moved: no request may wait for its limit.
    const results = await clock.atOnce(Promise.all([one.signBytes('a', '0x01'), two.signBytes('b', '0x02')]))
    assert.deepEqual(results, [{ signature: '0x01' }, { signature: '0x02' }])
    assert.equal(ids.size, 2)
    page.removeAllListeners('message')
    const pending = one.signBytes('a', '0x03')
    const rejected = assert.rejects(pending, /disconnected/)
    await once(page, 'message')
    replacement = await browser(server, () => ({ signature: '0x04' }))
    await clock.atOnce(rejected)
    assert.deepEqual(await clock.atOnce(two.signBytes('a', '0x04')), { signature: '0x04' })
  } finally { await one.close(); await two.close(); page?.terminate(); replacement?.terminate(); await server.stop() }
})

test('extension bridge bounds requests, times out, and creates an account-bound staged signer', async t => {
  const server = new BridgeServer({ port: 0, requestTimeoutMs: 30 })
  await server.start()
  let page
  const stages = []
  try {
    page = await browser(server, message => {
      if (message.method === 'accounts.list') return { accounts: [{ address: 'account', type: 'ed25519', source: 'test-wallet' }] }
      if (message.method === 'extrinsic.sign') { stages.push(message.params); return { signature: '0x' + '11'.repeat(64) } }
      return undefined
    })
    // From here on only the unanswered request below lets time pass.
    const clock = manualClock(t)
    const signer = await connectBridgeSigner(server.wsUrl, server.clientToken, { address: 'account' })
    try {
      assert.equal(signer.cryptoType, 0)
      signer.twoStage = true
      await signer.signPayload({ address: 'account' })
      await signer.signPayload({ address: 'account' })
      assert.equal(stages[0].moreComing, true)
      assert.equal(stages[1].moreComing, false)
      signer.beginTwoStageSigning()
      await signer.signPayload({ address: 'account' })
      assert.equal(stages[2].moreComing, true)
      assert.throws(() => signer.signPayload({ address: 'someone-else' }), /address mismatch/)
      // The page never answers this one: it must end exactly at the limit.
      const unanswered = server.request('bytes.sign', {})
      const timedOut = assert.rejects(unanswered, /timed out/)
      await clock.advance(29)
      assert.equal(await isSettled(unanswered), false, 'the request may use its whole limit')
      await clock.advance(1)
      assert.equal(await isSettled(unanswered), true, 'the request must end at its limit')
      await timedOut
      await assert.rejects(server.request('unknown.method'), /unsupported/)
    } finally { await signer.close() }
  } finally { page?.terminate(); await server.stop() }
})

test('extension bridge rejects invalid timeout budgets', () => {
  for (const timeoutMs of [0, -1, NaN, Infinity, 1.5]) assert.throws(() => new BridgeClient('ws://127.0.0.1:1', 'token', timeoutMs), /timeout/)
})
