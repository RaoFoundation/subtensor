#!/usr/bin/env node
'use strict'

/**
 * Clean-tarball smoke test for `@bittensor/sdk` and its matching platform
 * optionalDependency tarball.
 *
 * Installs the packed tarballs into a brand-new temporary consumer project
 * outside the monorepo, asserts that `@bittensor/sdk` carries NO bundled
 * `*.node` binary (loading strictly from `@bittensor/sdk-<platform>`), verifies
 * CJS + ESM + `./native` under `NAPI_RS_ENFORCE_VERSION_CHECK=1`, and runs a
 * real Chromium WASM smoke test bundled directly from `node_modules/@bittensor/sdk`.
 */

const assert = require('node:assert/strict')
const { execFileSync, spawn, spawnSync } = require('node:child_process')
const fs = require('node:fs')
const http = require('node:http')
const os = require('node:os')
const path = require('node:path')

function parseArgs(argv) {
  const args = {
    distDir: null,
    platformAbi: 'linux-x64-gnu',
    goldenJson: null,
    esbuildFrom: null,
    skipBrowser: false,
  }
  for (let i = 0; i < argv.length; i += 1) {
    switch (argv[i]) {
      case '--dist-dir':
        args.distDir = argv[++i]
        break
      case '--platform-abi':
        args.platformAbi = argv[++i]
        break
      case '--golden-json':
        args.goldenJson = argv[++i]
        break
      case '--esbuild-from':
        args.esbuildFrom = argv[++i]
        break
      case '--skip-browser':
        args.skipBrowser = true
        break
      default:
        throw new Error(`Unknown argument: ${argv[i]}`)
    }
  }
  if (!args.distDir || !args.goldenJson) {
    throw new Error(
      'Usage: smoke-test-ts-tarballs.cjs --dist-dir DIR --golden-json FILE [--platform-abi ABI] [--esbuild-from DIR] [--skip-browser]',
    )
  }
  return args
}

function compactLength(buffer, offset) {
  const first = buffer[offset]
  const mode = first & 0b11
  if (mode === 0) return { length: first >> 2, offset: offset + 1 }
  if (mode === 1) return { length: buffer.readUInt16LE(offset) >> 2, offset: offset + 2 }
  if (mode === 2) return { length: buffer.readUInt32LE(offset) >>> 2, offset: offset + 4 }
  const bytes = (first >> 2) + 4
  let length = 0
  for (let i = 0; i < bytes; i += 1) length += buffer[offset + 1 + i] * 256 ** i
  return { length, offset: offset + 1 + bytes }
}

function goldenMetadataHex(goldenJsonPath) {
  const golden = JSON.parse(fs.readFileSync(goldenJsonPath, 'utf8'))
  const raw = Buffer.from(golden.metadata.v15_hex.slice(2), 'hex')
  assert.equal(raw[0], 1)
  const decoded = compactLength(raw, 1)
  return raw.subarray(decoded.offset, decoded.offset + decoded.length).toString('hex')
}

function findNodeFiles(dir) {
  const found = []
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) found.push(...findNodeFiles(full))
    else if (entry.name.endsWith('.node')) found.push(full)
  }
  return found
}

function findChrome() {
  const candidates = [
    process.env.CHROME_BIN,
    process.env.CHROMIUM_BIN,
    'chromium',
    'chromium-browser',
    'google-chrome',
    'google-chrome-stable',
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
    '/opt/google/chrome/chrome',
  ].filter(Boolean)
  for (const candidate of candidates) {
    const res = spawnSync(candidate, ['--version'], { stdio: 'ignore' })
    if (res.status === 0) return candidate
  }
  throw new Error('Chromium is required for the clean-tarball browser smoke test')
}

function launchChrome(chrome, tmpDir, url) {
  const profile = path.join(tmpDir, 'chrome-profile')
  fs.mkdirSync(profile, { recursive: true })
  const child = spawn(
    chrome,
    [
      '--headless=new',
      '--disable-gpu',
      '--no-sandbox',
      '--disable-dev-shm-usage',
      '--remote-debugging-port=0',
      `--user-data-dir=${profile}`,
      url,
    ],
    { stdio: ['ignore', 'ignore', 'pipe'] },
  )
  let stderr = ''
  const devtools = new Promise((resolve, reject) => {
    const timeout = setTimeout(
      () => reject(new Error(`timed out waiting for Chromium DevTools\n${stderr}`)),
      15_000,
    )
    child.once('exit', (code, signal) => {
      clearTimeout(timeout)
      reject(new Error(`Chromium exited before DevTools was ready: ${code ?? signal}\n${stderr}`))
    })
    child.stderr.on('data', (chunk) => {
      stderr += String(chunk)
      const match = stderr.match(/DevTools listening on (ws:\/\/[^\s]+)/)
      if (match) {
        clearTimeout(timeout)
        resolve(match[1])
      }
    })
  })
  return { child, devtools }
}

function stopChrome(child) {
  if (!child || child.exitCode != null) return Promise.resolve()
  return new Promise((resolve) => {
    let done = false
    const finish = () => {
      if (done) return
      done = true
      clearTimeout(force)
      clearTimeout(giveUp)
      resolve()
    }
    child.once('exit', finish)
    const force = setTimeout(() => {
      if (child.exitCode == null) child.kill('SIGKILL')
    }, 2_000)
    const giveUp = setTimeout(finish, 5_000)
    child.kill()
  })
}

function cdp(wsUrl) {
  const socket = new WebSocket(wsUrl)
  let nextId = 1
  const pending = new Map()
  const events = []
  const ready = new Promise((resolve, reject) => {
    socket.addEventListener('open', resolve, { once: true })
    socket.addEventListener('error', () => reject(new Error('failed to connect to Chromium DevTools')), {
      once: true,
    })
  })
  socket.addEventListener('message', (event) => {
    const msg = JSON.parse(String(event.data))
    if (msg.id != null) {
      const entry = pending.get(msg.id)
      if (!entry) return
      pending.delete(msg.id)
      if (msg.error) entry.reject(new Error(msg.error.message))
      else entry.resolve(msg.result)
      return
    }
    events.push(msg)
  })
  return {
    ready,
    events,
    send(method, params = {}) {
      const id = nextId++
      return new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject })
        socket.send(JSON.stringify({ id, method, params }))
      })
    },
    close() {
      socket.close()
    },
  }
}

async function pageWebSocketUrl(browserWsUrl) {
  const httpUrl = new URL(browserWsUrl.replace(/^ws:/, 'http:').replace(/^wss:/, 'https:'))
  const response = await fetch(`${httpUrl.origin}/json/list`)
  const targets = await response.json()
  const page = targets.find((t) => t.type === 'page')
  if (!page?.webSocketDebuggerUrl) {
    throw new Error(`No Chromium page target found: ${JSON.stringify(targets)}`)
  }
  return page.webSocketDebuggerUrl
}

function serve(directory) {
  const server = http.createServer((req, res) => {
    const pathname = new URL(req.url ?? '/', 'http://127.0.0.1').pathname
    const filePath = path.join(directory, pathname === '/' ? '/index.html' : pathname)
    if (!filePath.startsWith(directory) || !fs.existsSync(filePath) || !fs.statSync(filePath).isFile()) {
      res.writeHead(404)
      res.end('not found')
      return
    }
    const ext = path.extname(filePath)
    const contentType =
      ext === '.html'
        ? 'text/html; charset=utf-8'
        : ext === '.js'
          ? 'text/javascript; charset=utf-8'
          : ext === '.wasm'
            ? 'application/wasm'
            : 'application/octet-stream'
    res.writeHead(200, {
      'content-type': contentType,
      'content-security-policy':
        "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; base-uri 'none'; object-src 'none'",
    })
    res.end(fs.readFileSync(filePath))
  })
  return new Promise((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      server.off('error', reject)
      resolve({ server, url: `http://127.0.0.1:${server.address().port}/` })
    })
  })
}

async function runBrowserSmoke(consumerDir, metadataHex, esbuildFrom) {
  const esbuildPath = esbuildFrom
    ? require.resolve('esbuild', { paths: [path.resolve(esbuildFrom)] })
    : require.resolve('esbuild')
  const esbuild = require(esbuildPath)

  const entryPath = path.join(consumerDir, 'browser-entry.mjs')
  const outdir = path.join(consumerDir, 'browser-site')
  fs.mkdirSync(outdir, { recursive: true })
  fs.writeFileSync(
    entryPath,
    `
import * as sdk from '@bittensor/sdk'

const metadataHex = ${JSON.stringify(metadataHex)}
const mnemonic = 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about'

function assert(cond, msg) {
  if (!cond) throw new Error(msg)
}
function hexToBytes(hex) {
  const out = new Uint8Array(hex.length / 2)
  for (let i = 0; i < out.length; i += 1) out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16)
  return out
}

try {
  const wasm = await sdk.initBrowser()
  assert(typeof wasm.Runtime === 'function', 'WASM Runtime missing')
  assert(typeof sdk.coreVersion() === 'string' && sdk.coreVersion().length > 0, 'coreVersion missing')

  const keypair = sdk.Keypair.fromMnemonic(mnemonic)
  const msg = new TextEncoder().encode('tarball-browser-smoke')
  const sig = keypair.sign(msg)
  assert(sig.length === 64, 'sr25519 signature length')
  assert(keypair.verify(msg, sig), 'signature verify failed')
  assert(sdk.ss58FromPublic(keypair.publicKey, 42) === keypair.ss58Address, 'SS58 roundtrip failed')

  const runtime = new sdk.Runtime(hexToBytes(metadataHex), 419, 1, 42)
  assert(runtime.specVersion === 419, 'specVersion mismatch')
  const call = runtime.composeCall('System', 'remark', { remark: new Uint8Array([1, 2, 3]) })
  const decoded = runtime.decodeCall(call)
  assert(decoded.call_module === 'System' && decoded.call_function === 'remark', 'decodeCall failed')

  window.__TARBALL_SMOKE_RESULT__ = { ok: true, address: keypair.ss58Address, callLength: call.length }
} catch (error) {
  window.__TARBALL_SMOKE_ERROR__ = {
    message: error instanceof Error ? error.message : String(error),
    stack: error instanceof Error ? error.stack : '',
  }
}
`,
  )

  await esbuild.build({
    entryPoints: [entryPath],
    bundle: true,
    format: 'esm',
    platform: 'browser',
    target: ['chrome110'],
    outdir,
    entryNames: '[name]',
    assetNames: 'assets/[name]-[hash]',
    loader: { '.wasm': 'file' },
    logLevel: 'silent',
  })
  fs.writeFileSync(
    path.join(outdir, 'index.html'),
    '<!doctype html><meta charset="utf-8"><script type="module" src="/browser-entry.js"></script>',
  )

  const chromePath = findChrome()
  const served = await serve(outdir)
  let chrome
  let client
  try {
    chrome = launchChrome(chromePath, consumerDir, new URL('/index.html', served.url).href)
    const wsUrl = await chrome.devtools
    client = cdp(await pageWebSocketUrl(wsUrl))
    await client.ready
    await client.send('Runtime.enable')
    await client.send('Page.enable')

    const deadline = Date.now() + 30_000
    for (;;) {
      const res = await client.send('Runtime.evaluate', {
        expression: 'window.__TARBALL_SMOKE_RESULT__ || window.__TARBALL_SMOKE_ERROR__ || null',
        returnByValue: true,
        awaitPromise: false,
      })
      const value = res.result?.value
      if (value?.ok) {
        console.log('clean-tarball browser smoke passed:', value)
        return
      }
      if (value?.message) {
        throw new Error(`Browser smoke failed: ${value.message}\n${value.stack ?? ''}`)
      }
      const ex = client.events.find((e) => e.method === 'Runtime.exceptionThrown')
      if (ex) throw new Error(JSON.stringify(ex.params?.exceptionDetails ?? ex.params))
      if (Date.now() > deadline) throw new Error('timed out waiting for browser smoke result')
      await new Promise((r) => setTimeout(r, 100))
    }
  } finally {
    client?.close()
    await stopChrome(chrome?.child)
    served.server.close()
  }
}

async function main() {
  const args = parseArgs(process.argv.slice(2))
  const distDir = path.resolve(args.distDir)
  const manifest = JSON.parse(fs.readFileSync(path.join(distDir, 'manifest.json'), 'utf8'))
  const platformEntry = manifest.packages.find((p) => p.platformArchABI === args.platformAbi)
  const mainEntry = manifest.packages.find((p) => p.name === '@bittensor/sdk')
  if (!platformEntry || !mainEntry) {
    throw new Error(`manifest.json missing @bittensor/sdk or platform ${args.platformAbi}`)
  }

  const metadataHex = goldenMetadataHex(path.resolve(args.goldenJson))
  const consumerDir = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-tarball-smoke-'))
  try {
    fs.writeFileSync(
      path.join(consumerDir, 'package.json'),
      `${JSON.stringify({ name: 'tarball-smoke-consumer', private: true, version: '0.0.0' }, null, 2)}\n`,
    )
    execFileSync(
      'npm',
      [
        'install',
        '--ignore-scripts',
        '--no-audit',
        '--no-fund',
        path.join(distDir, platformEntry.filename),
        path.join(distDir, mainEntry.filename),
      ],
      { cwd: consumerDir, stdio: 'inherit' },
    )

    // Verify zero *.node files exist inside @bittensor/sdk itself, and the
    // matching platform package holds the native binary.
    const installedSdkDir = path.join(consumerDir, 'node_modules', '@bittensor', 'sdk')
    const strayNode = findNodeFiles(installedSdkDir)
    assert.deepEqual(
      strayNode,
      [],
      `Expected zero .node files inside @bittensor/sdk, found: ${strayNode.join(', ')}`,
    )
    const expectedPlatformBinary = path.join(
      consumerDir,
      'node_modules',
      '@bittensor',
      `sdk-${args.platformAbi}`,
      `bittensor_sdk.${args.platformAbi}.node`,
    )
    assert.ok(
      fs.existsSync(expectedPlatformBinary),
      `Missing installed optionalDependency binary at ${expectedPlatformBinary}`,
    )

    // Run Node CJS + ESM + ./native verification strictly from the clean temp project.
    const expectedPqProver = args.platformAbi !== 'darwin-x64'
    const cjsScript = path.join(consumerDir, 'smoke.cjs')
    fs.writeFileSync(
      cjsScript,
      `
const assert = require('node:assert/strict')
const sdk = require('@bittensor/sdk')
const native = require('@bittensor/sdk/native')
const pkg = require('@bittensor/sdk/package.json')

assert.equal(pkg.name, '@bittensor/sdk')
assert.equal(pkg.version, ${JSON.stringify(manifest.version)})
assert.equal(typeof native.bindingVersion(), 'string')
assert.equal(native.ledgerEnabled(), true)
assert.equal(native.pqProverEnabled(), ${JSON.stringify(expectedPqProver)})
assert.equal(sdk.pqProverEnabled(), ${JSON.stringify(expectedPqProver)})

const alice = sdk.Keypair.fromUri('//Alice')
const msg = Buffer.from('tarball-node-smoke')
const sig = alice.sign(msg)
assert.equal(alice.verify(msg, sig), true)
assert.equal(sdk.ss58FromPublic(alice.publicKey, 42), alice.ss58Address)
assert.equal(sdk.blake2_256(msg).length, 32)

const intent = sdk.IntentCall.transfer(alice.ss58Address, 100n)
assert.deepEqual(new sdk.Policy({ maxSpendRao: 100n }).check(intent), [])
assert.notDeepEqual(new sdk.Policy({ maxSpendRao: 50n }).check(intent), [])

const runtime = new sdk.Runtime(Buffer.from(${JSON.stringify(metadataHex)}, 'hex'), 419, 1, 42)
const call = runtime.composeCall('System', 'remark', { remark: Buffer.from('ok') })
const decoded = runtime.decodeCall(call)
assert.equal(decoded.call_module, 'System')
assert.equal(decoded.call_function, 'remark')
console.log('clean-tarball Node CJS smoke passed:', { version: pkg.version, binding: native.bindingVersion() })
`,
    )
    execFileSync(process.execPath, [cjsScript], {
      cwd: consumerDir,
      stdio: 'inherit',
      env: { ...process.env, NAPI_RS_ENFORCE_VERSION_CHECK: '1' },
    })

    const esmScript = path.join(consumerDir, 'smoke.mjs')
    fs.writeFileSync(
      esmScript,
      `
import assert from 'node:assert/strict'
import { Keypair, BINDING_VERSION } from '@bittensor/sdk'
import * as browser from '@bittensor/sdk/browser'

assert.equal(typeof BINDING_VERSION, 'string')
const alice = Keypair.fromUri('//Alice')
assert.ok(alice.ss58Address.length > 0)
assert.equal(typeof browser.initBrowser, 'function')
console.log('clean-tarball Node ESM smoke passed:', { binding: BINDING_VERSION })
`,
    )
    execFileSync(process.execPath, [esmScript], {
      cwd: consumerDir,
      stdio: 'inherit',
      env: { ...process.env, NAPI_RS_ENFORCE_VERSION_CHECK: '1' },
    })

    if (!args.skipBrowser) {
      await runBrowserSmoke(consumerDir, metadataHex, args.esbuildFrom)
    }
  } finally {
    fs.rmSync(consumerDir, { recursive: true, force: true })
  }
}

main().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
