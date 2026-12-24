#!/usr/bin/env node
'use strict'

/**
 * Clean-tarball smoke test for `@bittensor/sdk` and its matching platform
 * optionalDependency tarball (Node CJS + ESM + `./native`, Chromium WASM for
 * both `@bittensor/sdk` and `@bittensor/sdk/browser` under strict CSP, plus
 * ephemeral local-registry automatic `optionalDependencies` selection).
 */

const assert = require('node:assert/strict')
const crypto = require('node:crypto')
const { execFileSync, spawn, spawnSync } = require('node:child_process')
const fs = require('node:fs')
const http = require('node:http')
const os = require('node:os')
const path = require('node:path')
const { EXPECTED_TARGETS, packDirectory, readTarballFile } = require('./ts-dist-lib.cjs')

const VALID_ABIS = new Set(EXPECTED_TARGETS.map((t) => t.platformArchABI))

function parseArgs(argv) {
  const args = {
    distDir: null,
    platformAbi: 'linux-x64-gnu',
    goldenJson: null,
    esbuildFrom: null,
    skipBrowser: false,
    skipRegistryTest: false,
    onlyRegistryTest: false,
    stubExternalDeps: false,
  }
  for (let i = 0; i < argv.length; i += 1) {
    switch (argv[i]) {
      case '--dist-dir': args.distDir = argv[++i]; break
      case '--platform-abi': args.platformAbi = argv[++i]; break
      case '--golden-json': args.goldenJson = argv[++i]; break
      case '--esbuild-from': args.esbuildFrom = argv[++i]; break
      case '--skip-browser': args.skipBrowser = true; break
      case '--skip-registry-test': args.skipRegistryTest = true; break
      case '--only-registry-test': args.onlyRegistryTest = true; break
      case '--stub-external-deps': args.stubExternalDeps = true; break
      default: throw new Error(`Unknown argument: ${argv[i]}`)
    }
  }
  if (!args.distDir || (!args.goldenJson && !args.onlyRegistryTest)) {
    throw new Error('Usage: smoke-test-ts-tarballs.cjs --dist-dir DIR --golden-json FILE [--platform-abi ABI] [--esbuild-from DIR]')
  }
  if (!VALID_ABIS.has(args.platformAbi)) throw new Error(`Unsupported --platform-abi: ${args.platformAbi}`)
  return args
}

function goldenMetadataHex(goldenJsonPath) {
  const raw = Buffer.from(JSON.parse(fs.readFileSync(goldenJsonPath, 'utf8')).metadata.v15_hex.slice(2), 'hex')
  assert.equal(raw[0], 1)
  const first = raw[1]
  const mode = first & 3
  let len, off
  if (mode === 0) { len = first >> 2; off = 2 }
  else if (mode === 1) { len = raw.readUInt16LE(1) >> 2; off = 3 }
  else if (mode === 2) { len = raw.readUInt32LE(1) >>> 2; off = 5 }
  else {
    const n = (first >> 2) + 4
    len = 0
    for (let i = 0; i < n; i += 1) len += raw[2 + i] * 256 ** i
    off = 2 + n
  }
  return raw.subarray(off, off + len).toString('hex')
}

function findNodeFiles(dir) {
  const out = []
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, e.name)
    if (e.isDirectory()) out.push(...findNodeFiles(full))
    else if (e.name.endsWith('.node')) out.push(full)
  }
  return out
}

function runCommandAsync(cmd, args, options = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(cmd, args, { stdio: 'inherit', ...options })
    child.once('error', reject)
    child.once('exit', (code, sig) => (code === 0 ? resolve() : reject(new Error(`${cmd} exited ${code ?? sig}`))))
  })
}

function findChrome() {
  const candidates = [
    process.env.CHROME_BIN, process.env.CHROMIUM_BIN,
    'chromium', 'chromium-browser', 'google-chrome', 'google-chrome-stable',
    '/usr/bin/google-chrome', '/usr/bin/google-chrome-stable', '/usr/bin/chromium',
    '/usr/bin/chromium-browser', '/opt/google/chrome/chrome',
  ].filter(Boolean)
  for (const c of candidates) {
    if (spawnSync(c, ['--version'], { stdio: 'ignore' }).status === 0) return c
  }
  throw new Error('Chromium is required for the clean-tarball browser smoke test')
}

function launchChrome(chrome, tmpDir, url) {
  const profile = path.join(tmpDir, 'chrome-profile')
  fs.mkdirSync(profile, { recursive: true })
  const child = spawn(chrome, [
    '--headless=new', '--disable-gpu', '--no-sandbox', '--disable-dev-shm-usage',
    '--remote-debugging-port=0', `--user-data-dir=${profile}`, url,
  ], { stdio: ['ignore', 'ignore', 'pipe'] })
  let stderr = ''
  const devtools = new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error(`Chromium DevTools timeout\n${stderr}`)), 15_000)
    child.once('exit', (c, s) => { clearTimeout(t); reject(new Error(`Chromium exited: ${c ?? s}\n${stderr}`)) })
    child.stderr.on('data', (chunk) => {
      stderr += String(chunk)
      const m = stderr.match(/DevTools listening on (ws:\/\/[^\s]+)/)
      if (m) { clearTimeout(t); resolve(m[1]) }
    })
  })
  return { child, devtools }
}

function stopChrome(child) {
  if (!child || child.exitCode != null) return Promise.resolve()
  return new Promise((resolve) => {
    let done = false
    const finish = () => { if (!done) { done = true; clearTimeout(f); clearTimeout(g); resolve() } }
    child.once('exit', finish)
    const f = setTimeout(() => { if (child.exitCode == null) child.kill('SIGKILL') }, 2_000)
    const g = setTimeout(finish, 5_000)
    child.kill()
  })
}

function cdp(wsUrl) {
  const socket = new WebSocket(wsUrl)
  let nextId = 1
  let closedReason = null
  const pending = new Map()
  const events = []
  const rejectAll = (reason) => {
    if (!closedReason) closedReason = reason
    for (const e of pending.values()) { clearTimeout(e.timer); e.reject(new Error(reason)) }
    pending.clear()
  }
  const ready = new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error('DevTools WebSocket connect timeout')), 15_000)
    socket.addEventListener('open', () => { clearTimeout(t); resolve() }, { once: true })
    socket.addEventListener('error', () => { clearTimeout(t); reject(new Error('DevTools WebSocket error')) }, { once: true })
    socket.addEventListener('close', () => { clearTimeout(t); reject(new Error('DevTools WebSocket closed before open')) }, { once: true })
  })
  socket.addEventListener('close', (e) => rejectAll(`DevTools WebSocket closed (${e.code})`))
  socket.addEventListener('error', () => rejectAll('DevTools WebSocket error'))
  socket.addEventListener('message', (event) => {
    const msg = JSON.parse(String(event.data))
    if (msg.id == null) { events.push(msg); return }
    const entry = pending.get(msg.id)
    if (!entry) return
    pending.delete(msg.id)
    clearTimeout(entry.timer)
    if (msg.error) entry.reject(new Error(msg.error.message))
    else entry.resolve(msg.result)
  })
  return {
    ready,
    events,
    send(method, params = {}, timeoutMs = 15_000) {
      if (closedReason || socket.readyState !== WebSocket.OPEN) {
        return Promise.reject(new Error(closedReason ?? 'DevTools WebSocket not open'))
      }
      const id = nextId++
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => { pending.delete(id); reject(new Error(`CDP ${method} timed out`)) }, timeoutMs)
        pending.set(id, { resolve, reject, timer })
        try { socket.send(JSON.stringify({ id, method, params })) }
        catch (err) { clearTimeout(timer); pending.delete(id); reject(err) }
      })
    },
    close() {
      rejectAll('DevTools client closed')
      if (socket.readyState === WebSocket.OPEN || socket.readyState === WebSocket.CONNECTING) socket.close()
    },
  }
}

function serve(directory) {
  const root = path.resolve(directory)
  const server = http.createServer((req, res) => {
    const pathname = new URL(req.url ?? '/', 'http://127.0.0.1').pathname
    const filePath = path.resolve(root, pathname === '/' ? 'index.html' : pathname.replace(/^\/+/, ''))
    const rel = path.relative(root, filePath)
    if (rel.startsWith('..') || path.isAbsolute(rel) || !fs.existsSync(filePath) || !fs.statSync(filePath).isFile()) {
      res.writeHead(404); res.end('not found'); return
    }
    const types = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript; charset=utf-8', '.wasm': 'application/wasm' }
    res.writeHead(200, {
      'content-type': types[path.extname(filePath)] ?? 'application/octet-stream',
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

async function runBrowserSmokeForSpecifier(consumerDir, metadataHex, esbuild, specifier, slug) {
  const entryPath = path.join(consumerDir, `browser-entry-${slug}.mjs`)
  const outdir = path.join(consumerDir, `browser-site-${slug}`)
  fs.mkdirSync(outdir, { recursive: true })
  fs.writeFileSync(entryPath, `
import * as sdk from ${JSON.stringify(specifier)}
const assert = (c, m) => { if (!c) throw new Error(m) }
const hex = (h) => Uint8Array.from({ length: h.length / 2 }, (_, i) => Number.parseInt(h.slice(i * 2, i * 2 + 2), 16))
try {
  const wasm = await sdk.initBrowser()
  assert(typeof wasm.Runtime === 'function' && sdk.coreVersion().length > 0, 'WASM init failed')
  assert(typeof globalThis.Buffer === 'undefined', 'unexpected Buffer polyfill')
  const kp = sdk.Keypair.fromMnemonic('abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about')
  const msg = new TextEncoder().encode('tarball-browser-smoke')
  const sig = kp.sign(msg)
  assert(sig.length === 64 && kp.verify(msg, sig), 'signing failed')
  assert(sdk.ss58FromPublic(kp.publicKey, 42) === kp.ss58Address, 'SS58 roundtrip failed')
  const rt = new sdk.Runtime(hex(${JSON.stringify(metadataHex)}), 419, 1, 42)
  const call = rt.composeCall('System', 'remark', { remark: new Uint8Array([1, 2, 3]) })
  const dec = rt.decodeCall(call)
  assert(dec.call_module === 'System' && dec.call_function === 'remark', 'decodeCall failed')
  window.__RES__ = { ok: true, specifier: ${JSON.stringify(specifier)}, address: kp.ss58Address, callLength: call.length }
} catch (e) {
  window.__ERR__ = { message: e instanceof Error ? e.message : String(e), stack: e instanceof Error ? e.stack : '' }
}
`)
  await esbuild.build({
    entryPoints: [entryPath], bundle: true, format: 'esm', platform: 'browser', target: ['chrome110'],
    outdir, entryNames: '[name]', assetNames: 'assets/[name]-[hash]', loader: { '.wasm': 'file' }, logLevel: 'silent',
  })
  fs.writeFileSync(path.join(outdir, 'index.html'), `<!doctype html><meta charset="utf-8"><script type="module" src="/browser-entry-${slug}.js"></script>`)
  const served = await serve(outdir)
  let chrome, client
  try {
    chrome = launchChrome(findChrome(), path.join(consumerDir, `chrome-${slug}`), new URL('/index.html', served.url).href)
    const wsUrl = await chrome.devtools
    const httpUrl = new URL(wsUrl.replace(/^ws:/, 'http:').replace(/^wss:/, 'https:'))
    const page = (await (await fetch(`${httpUrl.origin}/json/list`)).json()).find((t) => t.type === 'page')
    if (!page?.webSocketDebuggerUrl) throw new Error('No Chromium page target found')
    client = cdp(page.webSocketDebuggerUrl)
    await client.ready
    await client.send('Runtime.enable')
    await client.send('Page.enable')
    const deadline = Date.now() + 30_000
    for (;;) {
      const val = (await client.send('Runtime.evaluate', { expression: 'window.__RES__ || window.__ERR__ || null', returnByValue: true })).result?.value
      if (val?.ok) { console.log(`clean-tarball browser smoke (${specifier}) passed:`, val); return }
      if (val?.message) throw new Error(`Browser smoke (${specifier}) failed: ${val.message}\n${val.stack ?? ''}`)
      const ex = client.events.find((e) => e.method === 'Runtime.exceptionThrown')
      if (ex) throw new Error(JSON.stringify(ex.params?.exceptionDetails ?? ex.params))
      if (Date.now() > deadline) throw new Error(`Browser smoke (${specifier}) timed out`)
      await new Promise((r) => setTimeout(r, 100))
    }
  } finally {
    client?.close()
    await stopChrome(chrome?.child)
    served.server.close()
  }
}

async function runAutoOptionalDependencyTest(distDir, manifest, platformAbi, stubExternalDeps) {
  const autoDir = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-auto-optdep-'))
  const stubDir = path.join(autoDir, 'stubs')
  const projectDir = path.join(autoDir, 'project')
  const cacheDir = path.join(autoDir, 'npm-cache')
  fs.mkdirSync(stubDir, { recursive: true })
  fs.mkdirSync(projectDir, { recursive: true })

  const packuments = new Map()
  const tarballs = new Map()
  for (const entry of manifest.packages) {
    const tgzPath = path.join(distDir, entry.filename)
    const bytes = fs.readFileSync(tgzPath)
    tarballs.set(entry.filename, bytes)
    packuments.set(entry.name, {
      pkg: JSON.parse(readTarballFile(tgzPath, 'package/package.json')),
      shasum: crypto.createHash('sha1').update(bytes).digest('hex'),
      integrity: `sha512-${crypto.createHash('sha512').update(bytes).digest('base64')}`,
      filename: entry.filename,
    })
  }
  if (stubExternalDeps) {
    for (const [depName, depVer] of Object.entries(packuments.get('@bittensor/sdk').pkg.dependencies ?? {})) {
      const dir = path.join(stubDir, `stub-${depName}-${depVer}`)
      fs.mkdirSync(dir, { recursive: true })
      fs.writeFileSync(path.join(dir, 'package.json'), `${JSON.stringify({ name: depName, version: depVer, main: 'index.js' })}\n`)
      fs.writeFileSync(path.join(dir, 'index.js'), 'module.exports = {}\n')
      const tgzPath = packDirectory(dir, stubDir)
      const bytes = fs.readFileSync(tgzPath)
      const filename = path.basename(tgzPath)
      tarballs.set(filename, bytes)
      packuments.set(depName, {
        pkg: { name: depName, version: depVer, main: 'index.js' },
        shasum: crypto.createHash('sha1').update(bytes).digest('hex'),
        integrity: `sha512-${crypto.createHash('sha512').update(bytes).digest('base64')}`,
        filename,
      })
    }
  }

  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1')
      const origin = `http://127.0.0.1:${server.address().port}`
      if (url.pathname.startsWith('/tarballs/')) {
        const bytes = tarballs.get(decodeURIComponent(url.pathname.slice('/tarballs/'.length)))
        if (!bytes) { res.writeHead(404); res.end('not found'); return }
        res.writeHead(200, { 'content-type': 'application/octet-stream' }); res.end(bytes); return
      }
      const local = packuments.get(decodeURIComponent(url.pathname.replace(/^\/+/, '')))
      if (local) {
        const ver = local.pkg.version
        res.writeHead(200, { 'content-type': 'application/json' })
        res.end(JSON.stringify({
          name: local.pkg.name,
          'dist-tags': { latest: ver },
          versions: { [ver]: { ...local.pkg, dist: { shasum: local.shasum, integrity: local.integrity, tarball: `${origin}/tarballs/${encodeURIComponent(local.filename)}` } } },
        }))
        return
      }
      if (stubExternalDeps) { res.writeHead(404); res.end('{}'); return }
      const upstream = await fetch(`https://registry.npmjs.org${url.pathname}${url.search}`, {
        headers: { accept: req.headers.accept ?? 'application/json' },
        signal: AbortSignal.timeout(30_000),
      })
      res.writeHead(upstream.status, { 'content-type': upstream.headers.get('content-type') ?? 'application/json' })
      res.end(Buffer.from(await upstream.arrayBuffer()))
    } catch (e) {
      res.writeHead(502); res.end(JSON.stringify({ error: String(e) }))
    }
  })

  await new Promise((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => { server.off('error', reject); resolve() })
  })
  try {
    const regOrigin = `http://127.0.0.1:${server.address().port}`
    const userConfig = path.join(autoDir, 'user.npmrc')
    const globalConfig = path.join(autoDir, 'global.npmrc')
    fs.writeFileSync(userConfig, `registry=${regOrigin}/\n@bittensor:registry=${regOrigin}/\n`, { mode: 0o600 })
    fs.writeFileSync(globalConfig, '', { mode: 0o600 })
    const cleanEnv = { ...process.env }
    for (const k of Object.keys(cleanEnv)) {
      if (/^(npm_token|node_auth_token|npm_config_)/i.test(k)) delete cleanEnv[k]
    }
    cleanEnv.NPM_CONFIG_REGISTRY = regOrigin
    cleanEnv.NPM_CONFIG_USERCONFIG = userConfig
    cleanEnv.NPM_CONFIG_GLOBALCONFIG = globalConfig
    fs.writeFileSync(path.join(projectDir, 'package.json'), '{"name":"auto-optdep","private":true,"version":"0.0.0"}\n')
    await runCommandAsync('npm', [
      'install', '--ignore-scripts', '--no-audit', '--no-fund',
      '--cache', cacheDir, '--registry', regOrigin, `--@bittensor:registry=${regOrigin}`,
      `@bittensor/sdk@${manifest.version}`,
    ], { cwd: projectDir, env: cleanEnv })
    const scopeDir = path.join(projectDir, 'node_modules', '@bittensor')
    const installed = fs.readdirSync(scopeDir).sort()
    assert.deepEqual(installed, ['sdk', `sdk-${platformAbi}`].sort(), `unexpected @bittensor packages: ${JSON.stringify(installed)}`)
    assert.deepEqual(findNodeFiles(path.join(scopeDir, 'sdk')), [])
    assert.ok(fs.existsSync(path.join(scopeDir, `sdk-${platformAbi}`, `bittensor_sdk.${platformAbi}.node`)))
    if (!stubExternalDeps) {
      const expectPq = platformAbi !== 'darwin-x64'
      execFileSync(process.execPath, ['-e', `
const assert = require('node:assert/strict')
const native = require('@bittensor/sdk/native')
assert.equal(typeof native.bindingVersion(), 'string')
assert.equal(native.ledgerEnabled(), true)
assert.equal(native.pqProverEnabled(), ${JSON.stringify(expectPq)})
console.log('automatic optionalDependency selection passed:', { abi: ${JSON.stringify(platformAbi)}, binding: native.bindingVersion() })
`], { cwd: projectDir, stdio: 'inherit', env: { ...process.env, NAPI_RS_ENFORCE_VERSION_CHECK: '1' } })
    } else {
      console.log('automatic optionalDependency selection (stubbed deps) passed:', { abi: platformAbi, installed })
    }
  } finally {
    await new Promise((r) => server.close(r))
    fs.rmSync(autoDir, { recursive: true, force: true })
  }
}

async function main() {
  const args = parseArgs(process.argv.slice(2))
  const distDir = path.resolve(args.distDir)
  const manifest = JSON.parse(fs.readFileSync(path.join(distDir, 'manifest.json'), 'utf8'))
  if (args.onlyRegistryTest) {
    await runAutoOptionalDependencyTest(distDir, manifest, args.platformAbi, args.stubExternalDeps)
    return
  }
  const platformEntry = manifest.packages.find((p) => p.platformArchABI === args.platformAbi)
  const mainEntry = manifest.packages.find((p) => p.name === '@bittensor/sdk')
  if (!platformEntry || !mainEntry) throw new Error(`manifest.json missing @bittensor/sdk or ${args.platformAbi}`)

  const expectPq = args.platformAbi !== 'darwin-x64'
  const metadataHex = goldenMetadataHex(path.resolve(args.goldenJson))
  const consumerDir = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-tarball-smoke-'))
  try {
    fs.writeFileSync(path.join(consumerDir, 'package.json'), '{"name":"tarball-smoke","private":true,"version":"0.0.0"}\n')
    execFileSync('npm', [
      'install', '--ignore-scripts', '--no-audit', '--no-fund',
      path.join(distDir, platformEntry.filename), path.join(distDir, mainEntry.filename),
    ], { cwd: consumerDir, stdio: 'inherit' })

    assert.deepEqual(findNodeFiles(path.join(consumerDir, 'node_modules', '@bittensor', 'sdk')), [])
    assert.ok(fs.existsSync(path.join(consumerDir, 'node_modules', '@bittensor', `sdk-${args.platformAbi}`, `bittensor_sdk.${args.platformAbi}.node`)))

    const cjs = path.join(consumerDir, 'smoke.cjs')
    fs.writeFileSync(cjs, `
const assert = require('node:assert/strict')
const sdk = require('@bittensor/sdk')
const native = require('@bittensor/sdk/native')
const pkg = require('@bittensor/sdk/package.json')
const expectPq = ${JSON.stringify(expectPq)}
;(async () => {
  assert.equal(pkg.name, '@bittensor/sdk')
  assert.equal(pkg.version, ${JSON.stringify(manifest.version)})
  assert.equal(typeof native.bindingVersion(), 'string')
  assert.equal(native.ledgerEnabled(), true)
  assert.equal(native.pqProverEnabled(), expectPq)
  assert.equal(sdk.PQ_PROVER_ENABLED, expectPq)
  assert.equal(sdk.pqProverEnabled(), expectPq)
  if (!expectPq) {
    const z32 = Buffer.alloc(32), z64 = Buffer.alloc(64), z20 = Buffer.alloc(20)
    const calls = [
      ['migrateProof', [z32, z32, 0, z32]],
      ['proveMnemonicMigration', ['abandon '.repeat(11) + 'about', z32, 0, z32]],
      ['proveLedgerMigration', [z64, [44, 354, 0, 0, 0], z32, z32, 0, z32]],
      ['proveEvmMigration', [z64, [44, 60, 0, 0, 0], z20, z32, 0, z32]],
      ['proveLedgerMnemonicMigration', ['abandon '.repeat(11) + 'about', [44, 354, 0, 0, 0], z32, z32, 0, z32]],
      ['proveEvmMnemonicMigration', ['abandon '.repeat(11) + 'about', [44, 60, 0, 0, 0], z20, z32, 0, z32]],
    ]
    for (const [fn, fnArgs] of calls) {
      await assert.rejects(() => sdk[fn](...fnArgs), (e) => e instanceof sdk.CryptoError)
      await assert.rejects(() => native[fn](...fnArgs), /\[BITTENSOR_CORE:CRYPTO\]/)
    }
  }
  const alice = sdk.Keypair.fromUri('//Alice')
  const msg = Buffer.from('tarball-node-smoke')
  assert.equal(alice.verify(msg, alice.sign(msg)), true)
  assert.equal(sdk.ss58FromPublic(alice.publicKey, 42), alice.ss58Address)
  assert.equal(sdk.blake2_256(msg).length, 32)
  const intent = sdk.IntentCall.transfer(alice.ss58Address, 100n)
  assert.deepEqual(new sdk.Policy({ maxSpendRao: 100n }).check(intent), [])
  assert.notDeepEqual(new sdk.Policy({ maxSpendRao: 50n }).check(intent), [])
  const rt = new sdk.Runtime(Buffer.from(${JSON.stringify(metadataHex)}, 'hex'), 419, 1, 42)
  const dec = rt.decodeCall(rt.composeCall('System', 'remark', { remark: Buffer.from('ok') }))
  assert.equal(dec.call_module, 'System')
  assert.equal(dec.call_function, 'remark')
  console.log('clean-tarball Node CJS smoke passed:', { version: pkg.version, binding: native.bindingVersion(), pqProver: expectPq })
})().catch((e) => { console.error(e); process.exit(1) })
`)
    execFileSync(process.execPath, [cjs], { cwd: consumerDir, stdio: 'inherit', env: { ...process.env, NAPI_RS_ENFORCE_VERSION_CHECK: '1' } })

    const esm = path.join(consumerDir, 'smoke.mjs')
    fs.writeFileSync(esm, `
import assert from 'node:assert/strict'
import { Keypair, BINDING_VERSION } from '@bittensor/sdk'
import * as browser from '@bittensor/sdk/browser'
assert.equal(typeof BINDING_VERSION, 'string')
assert.ok(Keypair.fromUri('//Alice').ss58Address.length > 0)
assert.equal(typeof browser.initBrowser, 'function')
console.log('clean-tarball Node ESM smoke passed:', { binding: BINDING_VERSION })
`)
    execFileSync(process.execPath, [esm], { cwd: consumerDir, stdio: 'inherit', env: { ...process.env, NAPI_RS_ENFORCE_VERSION_CHECK: '1' } })

    if (!args.skipBrowser) {
      const esbuild = require(args.esbuildFrom ? require.resolve('esbuild', { paths: [path.resolve(args.esbuildFrom)] }) : require.resolve('esbuild'))
      await runBrowserSmokeForSpecifier(consumerDir, metadataHex, esbuild, '@bittensor/sdk', 'main')
      await runBrowserSmokeForSpecifier(consumerDir, metadataHex, esbuild, '@bittensor/sdk/browser', 'browser-subpath')
    }
    if (!args.skipRegistryTest) {
      await runAutoOptionalDependencyTest(distDir, manifest, args.platformAbi, args.stubExternalDeps)
    }
  } finally {
    fs.rmSync(consumerDir, { recursive: true, force: true })
  }
}

main().catch((err) => { console.error(err); process.exitCode = 1 })
