#!/usr/bin/env node
'use strict'

/**
 * Clean-tarball smoke test for `@bittensor/sdk` and its matching platform
 * optionalDependency tarball.
 *
 * 1. Installs the packed tarballs into a brand-new temporary consumer project
 *    outside the monorepo (`npm install --ignore-scripts`), asserts zero
 *    `*.node` binaries inside `@bittensor/sdk` itself, verifies Node CJS + ESM
 *    + `./native` under `NAPI_RS_ENFORCE_VERSION_CHECK=1` (including
 *    platform-parameterized `pqProverEnabled()` checks), and runs real
 *    Chromium WASM smoke tests importing both `@bittensor/sdk` and
 *    `@bittensor/sdk/browser` under strict CSP (`connect-src 'self'`).
 * 2. Starts an ephemeral local npm HTTP registry serving all 5 staged tarballs
 *    and installs ONLY `@bittensor/sdk@<ver>` (`npm install --ignore-scripts`)
 *    to verify npm automatically selects and installs solely the matching
 *    platform `optionalDependency` and loads its native addon.
 */

const assert = require('node:assert/strict')
const crypto = require('node:crypto')
const { execFileSync, spawn, spawnSync } = require('node:child_process')
const fs = require('node:fs')
const http = require('node:http')
const os = require('node:os')
const path = require('node:path')

const VALID_PLATFORM_ABIS = new Set([
  'linux-x64-gnu',
  'linux-arm64-gnu',
  'darwin-arm64',
  'darwin-x64',
])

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
      case '--skip-registry-test':
        args.skipRegistryTest = true
        break
      case '--only-registry-test':
        args.onlyRegistryTest = true
        break
      case '--stub-external-deps':
        args.stubExternalDeps = true
        break
      default:
        throw new Error(`Unknown argument: ${argv[i]}`)
    }
  }
  if (!args.distDir || (!args.goldenJson && !args.onlyRegistryTest)) {
    throw new Error(
      'Usage: smoke-test-ts-tarballs.cjs --dist-dir DIR --golden-json FILE [--platform-abi ABI] [--esbuild-from DIR] [--skip-browser]',
    )
  }
  if (!VALID_PLATFORM_ABIS.has(args.platformAbi)) {
    throw new Error(`Unsupported --platform-abi: ${args.platformAbi}`)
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
  let closedReason = null
  const pending = new Map()
  const events = []

  function rejectAll(reason) {
    if (!closedReason) closedReason = reason
    for (const entry of pending.values()) {
      clearTimeout(entry.timer)
      entry.reject(new Error(reason))
    }
    pending.clear()
  }

  const ready = new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new Error('timed out connecting to Chromium DevTools WebSocket'))
    }, 15_000)
    socket.addEventListener(
      'open',
      () => {
        clearTimeout(timer)
        resolve()
      },
      { once: true },
    )
    socket.addEventListener(
      'error',
      () => {
        clearTimeout(timer)
        reject(new Error('failed to connect to Chromium DevTools'))
      },
      { once: true },
    )
    socket.addEventListener(
      'close',
      () => {
        clearTimeout(timer)
        reject(new Error('Chromium DevTools WebSocket closed before open'))
      },
      { once: true },
    )
  })

  socket.addEventListener('close', (event) => {
    rejectAll(`Chromium DevTools WebSocket closed (code=${event.code})`)
  })
  socket.addEventListener('error', () => {
    rejectAll('Chromium DevTools WebSocket error')
  })
  socket.addEventListener('message', (event) => {
    const msg = JSON.parse(String(event.data))
    if (msg.id != null) {
      const entry = pending.get(msg.id)
      if (!entry) return
      pending.delete(msg.id)
      clearTimeout(entry.timer)
      if (msg.error) entry.reject(new Error(msg.error.message))
      else entry.resolve(msg.result)
      return
    }
    events.push(msg)
  })

  return {
    ready,
    events,
    send(method, params = {}, timeoutMs = 15_000) {
      if (closedReason || socket.readyState !== WebSocket.OPEN) {
        return Promise.reject(
          new Error(closedReason ?? `Chromium DevTools WebSocket not open (state=${socket.readyState})`),
        )
      }
      const id = nextId++
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          pending.delete(id)
          reject(new Error(`Chromium DevTools request ${method} timed out after ${timeoutMs}ms`))
        }, timeoutMs)
        pending.set(id, { resolve, reject, timer })
        try {
          socket.send(JSON.stringify({ id, method, params }))
        } catch (err) {
          clearTimeout(timer)
          pending.delete(id)
          reject(err)
        }
      })
    },
    close() {
      rejectAll('Chromium DevTools client closed')
      if (socket.readyState === WebSocket.OPEN || socket.readyState === WebSocket.CONNECTING) {
        socket.close()
      }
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
  const resolvedDir = path.resolve(directory)
  const server = http.createServer((req, res) => {
    const pathname = new URL(req.url ?? '/', 'http://127.0.0.1').pathname
    const relPath = pathname === '/' ? 'index.html' : pathname.replace(/^\/+/, '')
    const filePath = path.resolve(resolvedDir, relPath)
    const rel = path.relative(resolvedDir, filePath)
    if (
      rel.startsWith('..') ||
      path.isAbsolute(rel) ||
      !fs.existsSync(filePath) ||
      !fs.statSync(filePath).isFile()
    ) {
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

async function runBrowserSmokeForSpecifier(consumerDir, metadataHex, esbuild, specifier, slug) {
  const entryPath = path.join(consumerDir, `browser-entry-${slug}.mjs`)
  const outdir = path.join(consumerDir, `browser-site-${slug}`)
  fs.mkdirSync(outdir, { recursive: true })
  fs.writeFileSync(
    entryPath,
    `
import * as sdk from ${JSON.stringify(specifier)}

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
  assert(typeof globalThis.Buffer === 'undefined', 'unexpected Node Buffer polyfill in browser bundle')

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

  window.__TARBALL_SMOKE_RESULT__ = {
    ok: true,
    specifier: ${JSON.stringify(specifier)},
    address: keypair.ss58Address,
    callLength: call.length,
  }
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
    `<!doctype html><meta charset="utf-8"><script type="module" src="/browser-entry-${slug}.js"></script>`,
  )

  const chromePath = findChrome()
  const served = await serve(outdir)
  let chrome
  let client
  try {
    chrome = launchChrome(
      chromePath,
      path.join(consumerDir, `chrome-${slug}`),
      new URL('/index.html', served.url).href,
    )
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
        console.log(`clean-tarball browser smoke (${specifier}) passed:`, value)
        return
      }
      if (value?.message) {
        throw new Error(`Browser smoke (${specifier}) failed: ${value.message}\n${value.stack ?? ''}`)
      }
      const ex = client.events.find((e) => e.method === 'Runtime.exceptionThrown')
      if (ex) throw new Error(JSON.stringify(ex.params?.exceptionDetails ?? ex.params))
      if (Date.now() > deadline) {
        throw new Error(`timed out waiting for browser smoke result (${specifier})`)
      }
      await new Promise((r) => setTimeout(r, 100))
    }
  } finally {
    client?.close()
    await stopChrome(chrome?.child)
    served.server.close()
  }
}

async function runBrowserSmoke(consumerDir, metadataHex, esbuildFrom) {
  const esbuildPath = esbuildFrom
    ? require.resolve('esbuild', { paths: [path.resolve(esbuildFrom)] })
    : require.resolve('esbuild')
  const esbuild = require(esbuildPath)

  await runBrowserSmokeForSpecifier(consumerDir, metadataHex, esbuild, '@bittensor/sdk', 'main')
  await runBrowserSmokeForSpecifier(
    consumerDir,
    metadataHex,
    esbuild,
    '@bittensor/sdk/browser',
    'browser-subpath',
  )
}

function buildStubTarball(workDir, name, version) {
  const dir = path.join(workDir, `stub-${name}-${version}`)
  fs.mkdirSync(dir, { recursive: true })
  fs.writeFileSync(
    path.join(dir, 'package.json'),
    `${JSON.stringify({ name, version, main: 'index.js' }, null, 2)}\n`,
  )
  fs.writeFileSync(path.join(dir, 'index.js'), 'module.exports = {}\n')
  const packed = JSON.parse(
    execFileSync('npm', ['pack', '--ignore-scripts', '--json', '--pack-destination', workDir], {
      cwd: dir,
      encoding: 'utf8',
    }),
  )
  return fs.readFileSync(path.join(workDir, packed[0].filename))
}

async function startLocalRegistry(distDir, manifest, stubWorkDir, stubExternalDeps) {
  const packuments = new Map()
  const tarballs = new Map()

  for (const entry of manifest.packages) {
    const tgzPath = path.join(distDir, entry.filename)
    const bytes = fs.readFileSync(tgzPath)
    const shasum = crypto.createHash('sha1').update(bytes).digest('hex')
    const integrity = `sha512-${crypto.createHash('sha512').update(bytes).digest('base64')}`
    const pkg = JSON.parse(
      execFileSync('tar', ['-xOzf', tgzPath, 'package/package.json'], { encoding: 'utf8' }),
    )
    tarballs.set(entry.filename, bytes)
    packuments.set(entry.name, { pkg, shasum, integrity, filename: entry.filename })
  }

  let stubDeps = new Map()
  if (stubExternalDeps) {
    const mainPkg = packuments.get('@bittensor/sdk').pkg
    for (const [depName, depVer] of Object.entries(mainPkg.dependencies ?? {})) {
      const bytes = buildStubTarball(stubWorkDir, depName, depVer)
      const shasum = crypto.createHash('sha1').update(bytes).digest('hex')
      const integrity = `sha512-${crypto.createHash('sha512').update(bytes).digest('base64')}`
      const filename = `${depName}-${depVer}.tgz`
      tarballs.set(filename, bytes)
      stubDeps.set(depName, {
        pkg: { name: depName, version: depVer, main: 'index.js' },
        shasum,
        integrity,
        filename,
      })
    }
  }

  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1')
      const baseOrigin = `http://127.0.0.1:${server.address().port}`

      if (url.pathname.startsWith('/tarballs/')) {
        const filename = decodeURIComponent(url.pathname.slice('/tarballs/'.length))
        const bytes = tarballs.get(filename)
        if (!bytes) {
          res.writeHead(404)
          res.end('not found')
          return
        }
        res.writeHead(200, { 'content-type': 'application/octet-stream' })
        res.end(bytes)
        return
      }

      const pkgName = decodeURIComponent(url.pathname.replace(/^\/+/, ''))
      const localMeta = packuments.get(pkgName) ?? stubDeps.get(pkgName)
      if (localMeta) {
        const { pkg, shasum, integrity, filename } = localMeta
        const ver = pkg.version
        const doc = {
          name: pkg.name,
          'dist-tags': { latest: ver },
          versions: {
            [ver]: {
              ...pkg,
              dist: {
                shasum,
                integrity,
                tarball: `${baseOrigin}/tarballs/${encodeURIComponent(filename)}`,
              },
            },
          },
        }
        res.writeHead(200, { 'content-type': 'application/json' })
        res.end(JSON.stringify(doc))
        return
      }

      if (stubExternalDeps) {
        res.writeHead(404, { 'content-type': 'application/json' })
        res.end(JSON.stringify({ error: 'Not found' }))
        return
      }

      // Proxy external production dependency packuments (ethers, ws, etc.) to npmjs.org.
      const upstream = await fetch(`https://registry.npmjs.org${url.pathname}${url.search}`, {
        headers: { accept: req.headers.accept ?? 'application/json' },
        signal: AbortSignal.timeout(30_000),
      })
      const body = Buffer.from(await upstream.arrayBuffer())
      res.writeHead(upstream.status, {
        'content-type': upstream.headers.get('content-type') ?? 'application/json',
      })
      res.end(body)
    } catch (error) {
      res.writeHead(502, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ error: error instanceof Error ? error.message : String(error) }))
    }
  })

  await new Promise((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      server.off('error', reject)
      resolve()
    })
  })
  return { server, registryUrl: `http://127.0.0.1:${server.address().port}` }
}

function runCommandAsync(cmd, args, options = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(cmd, args, { stdio: 'inherit', ...options })
    child.once('error', reject)
    child.once('exit', (code, signal) => {
      if (code === 0) resolve()
      else reject(new Error(`${cmd} ${args.join(' ')} exited with ${code ?? signal}`))
    })
  })
}

async function runAutoOptionalDependencyTest(distDir, manifest, platformAbi, stubExternalDeps) {
  const autoDir = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-auto-optdep-'))
  const stubDir = path.join(autoDir, 'stubs')
  const projectDir = path.join(autoDir, 'project')
  const cacheDir = path.join(autoDir, 'npm-cache')
  fs.mkdirSync(stubDir, { recursive: true })
  fs.mkdirSync(projectDir, { recursive: true })

  const registry = await startLocalRegistry(distDir, manifest, stubDir, stubExternalDeps)
  try {
    fs.writeFileSync(
      path.join(projectDir, 'package.json'),
      `${JSON.stringify({ name: 'auto-optdep-consumer', private: true, version: '0.0.0' }, null, 2)}\n`,
    )
    await runCommandAsync(
      'npm',
      [
        'install',
        '--ignore-scripts',
        '--no-audit',
        '--no-fund',
        '--cache',
        cacheDir,
        '--registry',
        registry.registryUrl,
        `@bittensor/sdk@${manifest.version}`,
      ],
      { cwd: projectDir },
    )

    const scopeDir = path.join(projectDir, 'node_modules', '@bittensor')
    const installedNames = fs.readdirSync(scopeDir).sort()
    assert.deepEqual(
      installedNames,
      ['sdk', `sdk-${platformAbi}`].sort(),
      `Expected npm to automatically install only @bittensor/sdk and @bittensor/sdk-${platformAbi}, got ${JSON.stringify(installedNames)}`,
    )
    assert.deepEqual(findNodeFiles(path.join(scopeDir, 'sdk')), [])
    const installedBinary = path.join(
      scopeDir,
      `sdk-${platformAbi}`,
      `bittensor_sdk.${platformAbi}.node`,
    )
    assert.ok(fs.existsSync(installedBinary), `Missing auto-selected binary at ${installedBinary}`)

    if (!stubExternalDeps) {
      const expectPqProver = platformAbi !== 'darwin-x64'
      execFileSync(
        process.execPath,
        [
          '-e',
          `
const assert = require('node:assert/strict')
const native = require('@bittensor/sdk/native')
assert.equal(typeof native.bindingVersion(), 'string')
assert.equal(native.ledgerEnabled(), true)
assert.equal(native.pqProverEnabled(), ${JSON.stringify(expectPqProver)})
console.log('automatic optionalDependency selection passed:', { abi: ${JSON.stringify(platformAbi)}, binding: native.bindingVersion() })
`,
        ],
        {
          cwd: projectDir,
          stdio: 'inherit',
          env: { ...process.env, NAPI_RS_ENFORCE_VERSION_CHECK: '1' },
        },
      )
    } else {
      console.log('automatic optionalDependency selection (stubbed deps) passed:', {
        abi: platformAbi,
        installed: installedNames,
      })
    }
  } finally {
    await new Promise((resolve) => registry.server.close(resolve))
    fs.rmSync(autoDir, { recursive: true, force: true })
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

  if (args.onlyRegistryTest) {
    await runAutoOptionalDependencyTest(
      distDir,
      manifest,
      args.platformAbi,
      args.stubExternalDeps,
    )
    return
  }

  const expectPqProver = args.platformAbi !== 'darwin-x64'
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
    const cjsScript = path.join(consumerDir, 'smoke.cjs')
    fs.writeFileSync(
      cjsScript,
      `
const assert = require('node:assert/strict')
const sdk = require('@bittensor/sdk')
const native = require('@bittensor/sdk/native')
const pkg = require('@bittensor/sdk/package.json')

const expectPqProver = ${JSON.stringify(expectPqProver)}

async function run() {
  assert.equal(pkg.name, '@bittensor/sdk')
  assert.equal(pkg.version, ${JSON.stringify(manifest.version)})
  assert.equal(typeof native.bindingVersion(), 'string')
  assert.equal(native.ledgerEnabled(), true)
  assert.equal(native.pqProverEnabled(), expectPqProver)
  assert.equal(sdk.PQ_PROVER_ENABLED, expectPqProver)
  assert.equal(sdk.pqProverEnabled(), expectPqProver)

  if (!expectPqProver) {
    await assert.rejects(
      () => sdk.migrateProof(Buffer.alloc(32), Buffer.alloc(32), 0, Buffer.alloc(32)),
      (err) => err instanceof sdk.CryptoError && /not supported on this platform/i.test(err.message),
    )
  }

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
  console.log('clean-tarball Node CJS smoke passed:', {
    version: pkg.version,
    binding: native.bindingVersion(),
    pqProver: expectPqProver,
  })
}

run().catch((err) => {
  console.error(err)
  process.exit(1)
})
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

    if (!args.skipRegistryTest) {
      await runAutoOptionalDependencyTest(
        distDir,
        manifest,
        args.platformAbi,
        args.stubExternalDeps,
      )
    }
  } finally {
    fs.rmSync(consumerDir, { recursive: true, force: true })
  }
}

main().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
