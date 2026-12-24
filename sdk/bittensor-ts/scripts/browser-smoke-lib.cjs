'use strict'

/**
 * Shared Chromium/CDP/CSP static server and SCALE golden-metadata helpers used
 * by `sdk/bittensor-ts/scripts/browser-smoke.cjs` and `.github/scripts/smoke-test-ts-tarballs.cjs`.
 */

const assert = require('node:assert/strict')
const { spawn, spawnSync } = require('node:child_process')
const fs = require('node:fs')
const http = require('node:http')
const path = require('node:path')

function compactLength(buffer, offset) {
  const first = buffer[offset], mode = first & 0b11
  if (mode === 0) return { length: first >> 2, offset: offset + 1 }
  if (mode === 1) return { length: buffer.readUInt16LE(offset) >> 2, offset: offset + 2 }
  if (mode === 2) return { length: buffer.readUInt32LE(offset) >>> 2, offset: offset + 4 }
  const bytes = (first >> 2) + 4
  let length = 0
  for (let i = 0; i < bytes; i += 1) length += buffer[offset + 1 + i] * 256 ** i
  return { length, offset: offset + 1 + bytes }
}

function goldenMetadataHex(goldenJsonPath) {
  const raw = Buffer.from(JSON.parse(fs.readFileSync(goldenJsonPath, 'utf8')).metadata.v15_hex.slice(2), 'hex')
  assert.equal(raw[0], 1)
  const decoded = compactLength(raw, 1)
  return raw.subarray(decoded.offset, decoded.offset + decoded.length).toString('hex')
}

function serveStatic(directory, { extraConnectSrc = '' } = {}) {
  const rootDir = path.resolve(directory), connectSrc = extraConnectSrc ? `'self' ${extraConnectSrc}` : "'self'"
  const server = http.createServer((request, response) => {
    const pathname = new URL(request.url ?? '/', 'http://127.0.0.1').pathname
    const filePath = path.resolve(rootDir, `.${pathname === '/' ? '/index.html' : pathname}`)
    const rel = path.relative(rootDir, filePath)
    if (rel.startsWith('..') || path.isAbsolute(rel) || !fs.existsSync(filePath) || !fs.statSync(filePath).isFile()) {
      response.writeHead(404); response.end('not found'); return
    }
    const ext = path.extname(filePath)
    const contentType = ext === '.html' ? 'text/html; charset=utf-8' : ext === '.js' ? 'text/javascript; charset=utf-8' : ext === '.wasm' ? 'application/wasm' : 'application/octet-stream'
    response.writeHead(200, {
      'content-type': contentType,
      'content-security-policy': `default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src ${connectSrc}; base-uri 'none'; object-src 'none'`,
    })
    response.end(fs.readFileSync(filePath))
  })
  return new Promise((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => { server.off('error', reject); resolve({ server, url: `http://127.0.0.1:${server.address().port}/` }) })
  })
}

function findChrome({ required = true } = {}) {
  const candidates = [
    process.env.CHROME_BIN, process.env.CHROMIUM_BIN, 'chromium', 'chromium-browser',
    'google-chrome', 'google-chrome-stable', '/usr/bin/chromium', '/usr/bin/chromium-browser',
    '/snap/bin/chromium', '/opt/google/chrome/chrome',
  ].filter(Boolean)
  for (const c of candidates) if (spawnSync(c, ['--version'], { stdio: 'ignore' }).status === 0) return c
  if (!required) return undefined
  throw new Error('Chromium is required for browser smoke tests; install chromium or set CHROME_BIN')
}

function launchChrome(chrome, url, profileDir) {
  fs.mkdirSync(profileDir, { recursive: true })
  const child = spawn(
    chrome, ['--headless=new', '--disable-gpu', '--no-sandbox', '--disable-dev-shm-usage', '--remote-debugging-port=0', `--user-data-dir=${profileDir}`, url],
    { stdio: ['ignore', 'ignore', 'pipe'] },
  )
  let stderr = ''
  const devtools = new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error(`timed out waiting for Chromium DevTools\n${stderr}`)), 15_000)
    child.once('exit', (code, signal) => { clearTimeout(timeout); reject(new Error(`Chromium exited before DevTools was ready: ${code ?? signal}\n${stderr}`)) })
    child.stderr.on('data', (chunk) => {
      stderr += String(chunk)
      const m = stderr.match(/DevTools listening on (ws:\/\/[^\s]+)/)
      if (m) { clearTimeout(timeout); resolve(m[1]) }
    })
  })
  return { child, devtools }
}

function stopChrome(child) {
  if (child == null || child.exitCode != null) return Promise.resolve()
  return new Promise((resolve) => {
    let settled = false
    const finish = () => { if (!settled) { settled = true; clearTimeout(force); clearTimeout(giveUp); resolve() } }
    child.once('exit', finish)
    const force = setTimeout(() => { if (child.exitCode == null) child.kill('SIGKILL') }, 2_000)
    const giveUp = setTimeout(finish, 5_000)
    child.kill()
  })
}

function cdp(wsUrl, { requestTimeoutMs = 15_000 } = {}) {
  const socket = new WebSocket(wsUrl), pending = new Map(), events = []
  let nextId = 1, closedErr = null
  const failAll = (err) => {
    if (closedErr) return
    closedErr = err
    for (const { reject, timer } of pending.values()) { clearTimeout(timer); reject(err) }
    pending.clear()
  }
  const ready = new Promise((resolve, reject) => {
    socket.addEventListener('open', resolve, { once: true })
    socket.addEventListener('error', () => reject(new Error('failed to connect to Chromium DevTools')), { once: true })
  })
  socket.addEventListener('error', () => failAll(new Error('Chromium DevTools WebSocket error')))
  socket.addEventListener('close', (ev) => failAll(new Error(`Chromium DevTools WebSocket closed (${ev.code})`)))
  socket.addEventListener('message', (event) => {
    const message = JSON.parse(String(event.data))
    if (message.id != null) {
      const entry = pending.get(message.id)
      if (!entry) return
      pending.delete(message.id); clearTimeout(entry.timer)
      if (message.error) entry.reject(new Error(message.error.message))
      else entry.resolve(message.result)
      return
    }
    events.push(message)
  })
  return {
    ready, events,
    send(method, params = {}) {
      if (closedErr) return Promise.reject(closedErr)
      const id = nextId++
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => { pending.delete(id); reject(new Error(`CDP request ${method} timed out after ${requestTimeoutMs}ms`)) }, requestTimeoutMs)
        pending.set(id, { resolve, reject, timer })
        try { socket.send(JSON.stringify({ id, method, params })) }
        catch (err) { clearTimeout(timer); pending.delete(id); reject(err) }
      })
    },
    close() { try { socket.close() } catch {} },
  }
}

async function pageWebSocketUrl(browserWsUrl) {
  const httpUrl = new URL(browserWsUrl.replace(/^ws:/, 'http:').replace(/^wss:/, 'https:'))
  const targets = await (await fetch(`${httpUrl.origin}/json/list`, { signal: AbortSignal.timeout(10_000) })).json()
  const page = targets.find((target) => target.type === 'page')
  if (page?.webSocketDebuggerUrl == null) throw new Error(`could not find Chromium page target: ${JSON.stringify(targets)}`)
  return page.webSocketDebuggerUrl
}

async function waitForBrowserResult(client, timeoutMs = 30_000) {
  const deadline = Date.now() + timeoutMs
  for (;;) {
    const value = (await client.send('Runtime.evaluate', { expression: 'window.__SDK_BROWSER_RESULT__ || window.__SDK_BROWSER_ERROR__ || null', returnByValue: true, awaitPromise: false })).result?.value
    if (value?.ok) return value
    if (value?.message) throw new Error(`${value.message}\n${value.stack ?? ''}`)
    const exc = client.events.find((event) => event.method === 'Runtime.exceptionThrown')
    if (exc != null) throw new Error(JSON.stringify(exc.params?.exceptionDetails ?? exc.params))
    if (Date.now() > deadline) throw new Error('timed out waiting for browser smoke result')
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
}

async function withChromeSession(chromePath, url, profileDir, fn) {
  let chrome, client
  try {
    chrome = launchChrome(chromePath, url, profileDir)
    client = cdp(await pageWebSocketUrl(await chrome.devtools))
    await client.ready
    return await fn(client)
  } finally {
    client?.close()
    await stopChrome(chrome?.child)
  }
}

async function runBrowserSmokePage(chromePath, url, profileDir, { timeoutMs = 30_000 } = {}) {
  return withChromeSession(chromePath, url, profileDir, async (client) => {
    await client.send('Runtime.enable')
    await client.send('Page.enable')
    return waitForBrowserResult(client, timeoutMs)
  })
}

module.exports = {
  cdp, compactLength, findChrome, goldenMetadataHex, launchChrome,
  pageWebSocketUrl, runBrowserSmokePage, serveStatic, stopChrome, waitForBrowserResult, withChromeSession,
}
