#!/usr/bin/env node
'use strict'

/**
 * Clean-consumer smoke test for packed `@bittensor/sdk` tarballs:
 *  1. Direct isolated install (Node CJS + ESM + unconditional version-mismatch check)
 *  2. Headless Chromium nested-route CSP/WASM check on `@bittensor/sdk` and `@bittensor/sdk/browser`
 *  3. Ephemeral local npm registry check verifying automatic `optionalDependencies` selection
 */

const assert = require('node:assert/strict')
const crypto = require('node:crypto')
const fs = require('node:fs')
const http = require('node:http')
const os = require('node:os')
const path = require('node:path')
const { execFileSync, spawn } = require('node:child_process')
const { parseArgs } = require('node:util')
const {
  EXPECTED_TARGETS,
  createIsolatedNpmContext,
  extractSafeTarball,
  packDirectory,
  readTarballFile,
} = require('./ts-dist-lib.cjs')

const DIST_LIB_PATH = path.resolve(__dirname, 'ts-dist-lib.cjs')

function parseCli(argv) {
  const { values } = parseArgs({
    args: argv,
    strict: true,
    allowPositionals: false,
    options: {
      'dist-dir': { type: 'string' },
      'platform-abi': { type: 'string' },
      'golden-json': { type: 'string' },
      'esbuild-from': { type: 'string' },
      'skip-browser': { type: 'boolean', default: false },
      'skip-registry-test': { type: 'boolean', default: false },
      'only-registry-test': { type: 'boolean', default: false },
      'stub-external-deps': { type: 'boolean', default: false },
    },
  })
  if (!values['dist-dir'] || !values['platform-abi'] || (!values['only-registry-test'] && !values['golden-json'])) {
    throw new Error('Usage: smoke-test-ts-tarballs.cjs --dist-dir DIR --platform-abi ABI [--golden-json PATH] [--esbuild-from DIR]')
  }
  return values
}

function resolveSdkScript(esbuildFrom, scriptName) {
  const candidates = [
    path.resolve(__dirname, scriptName),
    esbuildFrom && path.resolve(esbuildFrom, 'scripts', scriptName),
    path.resolve(__dirname, '../../sdk/bittensor-ts/scripts', scriptName),
  ].filter(Boolean)
  for (const p of candidates) {
    if (fs.existsSync(p)) return p
  }
  throw new Error(`Could not find ${scriptName} in ${candidates.join(', ')}`)
}

function findNodeFiles(dir) {
  if (!fs.existsSync(dir)) return []
  return fs.readdirSync(dir, { recursive: true })
    .map(String)
    .filter((rel) => rel.endsWith('.node'))
    .map((rel) => path.join(dir, rel))
}

function runCommandAsync(command, args, options) {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, { ...options, stdio: 'inherit' })
    child.once('error', reject)
    child.once('exit', (code, signal) => {
      if (code === 0) resolve()
      else reject(new Error(`${command} ${args.join(' ')} exited with ${code ?? signal}`))
    })
  })
}

function buildBrowserSmokeEntry(specifier, opaqueMetadataHex, hexToBytesSource = null) {
  const hexHelper = hexToBytesSource ?? require(resolveSdkScript(null, 'browser-smoke-lib.cjs')).HEX_TO_BYTES_SOURCE
  return `
import * as sdk from ${JSON.stringify(specifier)}
const assert = (c, m) => { if (!c) throw new Error(m) }
${hexHelper}
;(async () => {
  await sdk.initBrowser()
  assert(typeof sdk.coreVersion() === 'string' && sdk.coreVersion().length > 0, 'coreVersion')
  const alice = sdk.Keypair.fromUri('//Alice')
  assert(alice.verify(new TextEncoder().encode('smoke'), alice.sign(new TextEncoder().encode('smoke'))), 'sign/verify')
  assert(sdk.evaluatePolicy('protected.delay', { raw: '30s', block_time: 12 }) === 2, 'evaluatePolicy 30s')
  assert(sdk.evaluatePolicy('protected.delay', { raw: '42s', block_time: 12 }) === 4, 'evaluatePolicy 42s')
  const metaBytes = sdk.decodeOptionalOpaqueMetadata(hexToBytes(${JSON.stringify(opaqueMetadataHex)}))
  assert(metaBytes instanceof Uint8Array && metaBytes.length > 0, 'decodeOptionalOpaqueMetadata')
  const rt = new sdk.Runtime(metaBytes, 419, 1, 42)
  const dec = rt.decodeCall(rt.composeCall('System', 'remark', { remark: new Uint8Array([1, 2, 3]) }))
  assert(dec.call_module === 'System' && dec.call_function === 'remark', 'runtime decode')
  window.__SDK_BROWSER_RESULT__ = { ok: true, address: alice.ss58Address }
})().catch((e) => { window.__SDK_BROWSER_ERROR__ = { message: String(e?.message ?? e), stack: String(e?.stack ?? '') } })
`
}

async function runBrowserSmokeForSpecifier(
  consumerDir, opaqueMetadataHex, esbuild, browserLib, specifier, label, { splitSubpath = false } = {},
) {
  const outdir = path.join(consumerDir, `browser-dist-${label}`)
  const baseDir = splitSubpath ? path.join(outdir, 'app') : outdir
  const nestedDir = path.join(baseDir, 'nested', 'route')
  const entryPath = path.join(consumerDir, `browser-entry-${label}.mjs`)
  fs.writeFileSync(entryPath, buildBrowserSmokeEntry(specifier, opaqueMetadataHex, browserLib.HEX_TO_BYTES_SOURCE))
  // M6 + L22: share esbuild bundling & nested-route HTML helpers via browser-smoke-lib.cjs.
  await browserLib.buildBrowserEsmBundle(esbuild, {
    entryPoints: [entryPath],
    outdir: splitSubpath ? baseDir : undefined,
    outfile: splitSubpath ? undefined : path.join(baseDir, 'entry.js'),
    splitting: splitSubpath,
    entryNames: 'entry',
    conditions: ['browser', 'import'],
    target: undefined,
    absWorkingDir: consumerDir,
  })
  const scriptSrc = splitSubpath ? '/app/entry.js' : '/entry.js'
  const routePath = splitSubpath ? '/app/nested/route/index.html' : '/nested/route/index.html'
  browserLib.writeModuleHtml(path.join(nestedDir, 'index.html'), scriptSrc)
  // L-11: share static-server + Chromium page execution helper via browser-smoke-lib.cjs.
  const [{ result }] = await browserLib.runServedBrowserPages(outdir, [routePath], {
    profileDir: path.join(consumerDir, `chrome-${label}`),
    timeoutMs: 30_000,
  })
  assert.equal(result.ok, true)
  console.log(`clean-tarball nested-route browser smoke (${label}) passed:`, result)
}

async function withLocalRegistry(distDir, manifest, stubExternalDeps, fn) {
  // L-8: place try/finally immediately after mkdtempSync so any packing/startup error cleans stageDir.
  const stageDir = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-local-reg-'))
  let server = null
  let npmCtx = null
  try {
    const packuments = new Map()
    const tarballs = new Map()
    const tarballPaths = new Map()
    for (const entry of manifest.packages) {
      const tgzPath = path.join(distDir, entry.filename)
      const pkg = JSON.parse(readTarballFile(tgzPath, 'package/package.json'))
      let effectivePath = tgzPath
      let bytes = fs.readFileSync(tgzPath)
      if (stubExternalDeps && pkg.name === '@bittensor/sdk' && pkg.dependencies) {
        const stage = path.join(stageDir, 'repack-main')
        extractSafeTarball(tgzPath, stage)
        const pkgDir = path.join(stage, 'package')
        delete pkg.dependencies
        fs.writeFileSync(path.join(pkgDir, 'package.json'), `${JSON.stringify(pkg, null, 2)}\n`)
        effectivePath = packDirectory(pkgDir, stageDir)
        bytes = fs.readFileSync(effectivePath)
      }
      tarballPaths.set(entry.filename, effectivePath)
      tarballs.set(entry.filename, bytes)
      packuments.set(pkg.name, {
        pkg,
        filename: entry.filename,
        shasum: crypto.createHash('sha1').update(bytes).digest('hex'),
        integrity: `sha512-${crypto.createHash('sha512').update(bytes).digest('base64')}`,
      })
    }
    server = http.createServer(async (req, res) => {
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
    const regOrigin = `http://127.0.0.1:${server.address().port}`
    npmCtx = createIsolatedNpmContext(regOrigin, { prefix: 'bittensor-ts-smoke-npm-' })
    return await fn(regOrigin, npmCtx, path.join(stageDir, 'npm-cache'), tarballPaths)
  } finally {
    npmCtx?.cleanup()
    if (server?.listening) await new Promise((r) => server.close(r))
    fs.rmSync(stageDir, { recursive: true, force: true })
  }
}

async function installFromLocalRegistry(projectDir, distDir, manifest, stubExternalDeps, installArgsOrFn, projectName) {
  await withLocalRegistry(distDir, manifest, stubExternalDeps, async (regOrigin, npmCtx, cacheDir, tarballPaths) => {
    fs.writeFileSync(path.join(projectDir, 'package.json'), `${JSON.stringify({ name: projectName, private: true, version: '0.0.0' })}\n`)
    // M14: allow callers to resolve stubbed tarball paths (when `--stub-external-deps` is set)
    // so full consumer & addon-free browser tests never try to fetch external deps from npmjs.org.
    const installArgs = typeof installArgsOrFn === 'function' ? installArgsOrFn(tarballPaths) : installArgsOrFn
    await runCommandAsync('npm', [
      'install', '--ignore-scripts', '--no-audit', '--no-fund',
      '--cache', cacheDir, '--registry', regOrigin, `--@bittensor:registry=${regOrigin}`,
      ...installArgs,
    ], { cwd: projectDir, env: npmCtx.env })
  })
}

async function runAutoOptionalDependencyTest(distDir, manifest, platformAbi, stubExternalDeps, capHelper) {
  const projectDir = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-auto-optdep-'))
  try {
    await installFromLocalRegistry(projectDir, distDir, manifest, stubExternalDeps, [`@bittensor/sdk@${manifest.version}`], 'auto-optdep')
    const scopeDir = path.join(projectDir, 'node_modules', '@bittensor')
    const installed = fs.readdirSync(scopeDir).sort()
    assert.deepEqual(installed, ['sdk', `sdk-${platformAbi}`].sort(), `unexpected @bittensor packages: ${JSON.stringify(installed)}`)
    assert.deepEqual(findNodeFiles(path.join(scopeDir, 'sdk')), [])
    assert.ok(fs.existsSync(path.join(scopeDir, `sdk-${platformAbi}`, `bittensor_sdk.${platformAbi}.node`)))
    if (!stubExternalDeps) {
      const targetMeta = EXPECTED_TARGETS.find((t) => t.platformArchABI === platformAbi)
      if (!targetMeta) throw new Error(`Unknown platform ABI: ${platformAbi}`)
      const expectPq = Boolean(targetMeta.pqProver)
      const cleanNodeEnv = { ...process.env }
      delete cleanNodeEnv.NAPI_RS_ENFORCE_VERSION_CHECK
      execFileSync(process.execPath, ['-e', `
const native = require('@bittensor/sdk/native')
const { assertNativeCapabilities } = require(${JSON.stringify(capHelper)})
assertNativeCapabilities({ native, expectPq: ${JSON.stringify(expectPq)} })
  .then(() => console.log('automatic optionalDependency selection passed:', { abi: ${JSON.stringify(platformAbi)}, binding: native.bindingVersion() }))
  .catch((e) => { console.error(e); process.exit(1) })
`], { cwd: projectDir, stdio: 'inherit', env: cleanNodeEnv })
    } else {
      console.log('automatic optionalDependency selection (stubbed deps) passed:', { abi: platformAbi, installed })
    }
  } finally {
    fs.rmSync(projectDir, { recursive: true, force: true })
  }
}

async function runAddonFreeBrowserImportTest(distDir, mainEntry, manifest, stubExternalDeps = false) {
  const projectDir = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-browser-only-'))
  try {
    await installFromLocalRegistry(
      projectDir, distDir, manifest, stubExternalDeps,
      (tarballPaths) => ['--omit=optional', tarballPaths.get(mainEntry.filename)],
      'browser-only-smoke',
    )
    assert.deepEqual(findNodeFiles(path.join(projectDir, 'node_modules', '@bittensor')), [])
    const checkScript = `
import assert from 'node:assert/strict'
import * as browser from '@bittensor/sdk/browser'
assert.equal(typeof browser.initBrowser, 'function')
assert.equal(typeof browser.evaluatePolicy, 'function')
assert.equal(typeof browser.Keypair, 'function')
assert.throws(() => browser.evaluatePolicy('protected.delay', { raw: '1m', block_time: 12 }), /initBrowser/)
// M8: verify default await initBrowser() + WASM crypto + shared policy evaluation work in plain Node/SSR without native addons!
await browser.initBrowser()
const kp = browser.Keypair.fromMnemonic('abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about')
assert.ok(typeof kp.ss58Address === 'string' && kp.ss58Address.length > 0)
assert.equal(browser.evaluatePolicy('protected.delay', { raw: '1m', block_time: 12 }), 5)
`
    // M8 + L10: verify addon-free import AND default initBrowser() work both with `--conditions=browser` AND in plain Node (SSR).
    execFileSync(process.execPath, ['--conditions=browser', '--input-type=module', '-e', checkScript], { cwd: projectDir, stdio: 'inherit' })
    execFileSync(process.execPath, ['--input-type=module', '-e', checkScript], { cwd: projectDir, stdio: 'inherit' })
    console.log('addon-free @bittensor/sdk/browser import + initBrowser() check passed (with and without --conditions=browser)')
  } finally {
    fs.rmSync(projectDir, { recursive: true, force: true })
  }
}

function assertVersionMismatchGuard(consumerDir, platPkgDir, expectedVersion, cleanNodeEnv) {
  // H1: walk the full cause/errors chain because @napi-rs/cli@3.7.2 nests loadErrors under error.cause.
  const platPkgJson = path.join(platPkgDir, 'package.json')
  const origPlatPkg = fs.readFileSync(platPkgJson, 'utf8')
  try {
    const mutated = JSON.parse(origPlatPkg)
    mutated.version = '99.99.99'
    fs.writeFileSync(platPkgJson, `${JSON.stringify(mutated, null, 2)}\n`)
    execFileSync(process.execPath, ['-e', `
const assert = require('node:assert/strict')
const { collectErrorText } = require(${JSON.stringify(DIST_LIB_PATH)})
assert.throws(
  () => require('@bittensor/sdk/native'),
  (e) => collectErrorText(e).includes(${JSON.stringify(`expected ${expectedVersion} but got 99.99.99`)}),
)
console.log('unconditional version-mismatch guard passed (NAPI_RS_ENFORCE_VERSION_CHECK unset)')
`], { cwd: consumerDir, stdio: 'inherit', env: cleanNodeEnv })
  } finally {
    fs.writeFileSync(platPkgJson, origPlatPkg)
  }
}

async function main() {
  const args = parseCli(process.argv.slice(2))
  const distDir = path.resolve(args['dist-dir'])
  const platformAbi = args['platform-abi']
  const manifest = JSON.parse(fs.readFileSync(path.join(distDir, 'manifest.json'), 'utf8'))
  const capHelper = resolveSdkScript(args['esbuild-from'], 'check-pq-prover-disabled.cjs')
  if (args['only-registry-test']) {
    await runAutoOptionalDependencyTest(distDir, manifest, platformAbi, args['stub-external-deps'], capHelper)
    return
  }
  const platformEntry = manifest.packages.find((p) => p.platformArchABI === platformAbi)
  const mainEntry = manifest.packages.find((p) => p.name === '@bittensor/sdk')
  if (!platformEntry || !mainEntry) throw new Error(`manifest.json missing @bittensor/sdk or ${platformAbi}`)

  const browserLib = require(resolveSdkScript(args['esbuild-from'], 'browser-smoke-lib.cjs'))
  const targetMeta = EXPECTED_TARGETS.find((t) => t.platformArchABI === platformAbi)
  if (!targetMeta) throw new Error(`Unknown platform ABI: ${platformAbi}`)
  const expectPq = Boolean(targetMeta.pqProver)
  const opaqueMetadataHex = browserLib.goldenOpaqueMetadataHex(path.resolve(args['golden-json']))
  const consumerDir = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-tarball-smoke-'))
  const cleanNodeEnv = { ...process.env }
  delete cleanNodeEnv.NAPI_RS_ENFORCE_VERSION_CHECK

  try {
    await installFromLocalRegistry(
      consumerDir, distDir, manifest, args['stub-external-deps'],
      (tarballPaths) => [tarballPaths.get(platformEntry.filename), tarballPaths.get(mainEntry.filename)],
      'tarball-smoke',
    )

    const platPkgDir = path.join(consumerDir, 'node_modules', '@bittensor', `sdk-${platformAbi}`)
    assert.deepEqual(findNodeFiles(path.join(consumerDir, 'node_modules', '@bittensor', 'sdk')), [])
    assert.ok(fs.existsSync(path.join(platPkgDir, `bittensor_sdk.${platformAbi}.node`)))

    const cjs = path.join(consumerDir, 'smoke.cjs')
    fs.writeFileSync(cjs, `
const assert = require('node:assert/strict')
const sdk = require('@bittensor/sdk')
const native = require('@bittensor/sdk/native')
const pkg = require('@bittensor/sdk/package.json')
const { assertNativeCapabilities } = require(${JSON.stringify(capHelper)})
const expectPq = ${JSON.stringify(expectPq)}
;(async () => {
  assert.equal(pkg.name, '@bittensor/sdk')
  assert.equal(pkg.version, ${JSON.stringify(manifest.version)})
  await assertNativeCapabilities({ native, sdk, expectPq })
  const alice = sdk.Keypair.fromUri('//Alice')
  const msg = Buffer.from('tarball-node-smoke')
  assert.equal(alice.verify(msg, alice.sign(msg)), true)
  assert.equal(sdk.ss58FromPublic(alice.publicKey, 42), alice.ss58Address)
  assert.equal(sdk.blake2_256(msg).length, 32)
  const intent = sdk.IntentCall.transfer(alice.ss58Address, 100n)
  assert.deepEqual(new sdk.Policy({ maxSpendRao: 100n }).check(intent), [])
  assert.notDeepEqual(new sdk.Policy({ maxSpendRao: 50n }).check(intent), [])
  const metaBytes = sdk.decodeOptionalOpaqueMetadata(Buffer.from(${JSON.stringify(opaqueMetadataHex)}, 'hex'))
  assert.ok(metaBytes && metaBytes.length > 0)
  const rt = new sdk.Runtime(metaBytes, 419, 1, 42)
  const dec = rt.decodeCall(rt.composeCall('System', 'remark', { remark: Buffer.from('ok') }))
  assert.equal(dec.call_module, 'System')
  assert.equal(dec.call_function, 'remark')
  console.log('clean-tarball Node CJS smoke passed:', { version: pkg.version, binding: native.bindingVersion(), pqProver: expectPq })
})().catch((e) => { console.error(e); process.exit(1) })
`)
    execFileSync(process.execPath, [cjs], { cwd: consumerDir, stdio: 'inherit', env: cleanNodeEnv })

    assertVersionMismatchGuard(consumerDir, platPkgDir, manifest.version, cleanNodeEnv)

    const esm = path.join(consumerDir, 'smoke.mjs')
    fs.writeFileSync(esm, `
import assert from 'node:assert/strict'
import { Keypair, BINDING_VERSION } from '@bittensor/sdk'
import { bindingVersion } from '@bittensor/sdk/native'
import * as browser from '@bittensor/sdk/browser'
assert.equal(typeof BINDING_VERSION, 'string')
assert.equal(bindingVersion(), BINDING_VERSION)
assert.ok(Keypair.fromUri('//Alice').ss58Address.length > 0)
assert.equal(typeof browser.initBrowser, 'function')
console.log('clean-tarball Node ESM smoke passed:', { binding: BINDING_VERSION })
`)
    execFileSync(process.execPath, [esm], { cwd: consumerDir, stdio: 'inherit', env: cleanNodeEnv })

    if (!args['skip-browser']) {
      await runAddonFreeBrowserImportTest(distDir, mainEntry, manifest, args['stub-external-deps'])
      const esbuild = require(args['esbuild-from'] ? require.resolve('esbuild', { paths: [path.resolve(args['esbuild-from'])] }) : require.resolve('esbuild'))
      await runBrowserSmokeForSpecifier(consumerDir, opaqueMetadataHex, esbuild, browserLib, '@bittensor/sdk', 'main')
      await runBrowserSmokeForSpecifier(consumerDir, opaqueMetadataHex, esbuild, browserLib, '@bittensor/sdk/browser', 'browser-subpath')
      await runBrowserSmokeForSpecifier(consumerDir, opaqueMetadataHex, esbuild, browserLib, '@bittensor/sdk/browser', 'browser-split-subpath', { splitSubpath: true })
    }
    if (!args['skip-registry-test']) {
      await runAutoOptionalDependencyTest(distDir, manifest, platformAbi, args['stub-external-deps'], capHelper)
    }
  } finally {
    fs.rmSync(consumerDir, { recursive: true, force: true })
  }
}

if (require.main === module) {
  main().catch((err) => { console.error(err instanceof Error ? err.message : err); process.exitCode = 1 })
}

module.exports = { assertVersionMismatchGuard, buildBrowserSmokeEntry }
