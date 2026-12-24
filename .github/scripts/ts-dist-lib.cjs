#!/usr/bin/env node
'use strict'

/**
 * Authoritative TypeScript SDK npm release contract:
 * pure SemVer 2.0.0 parser/comparator, shared `ts-targets.json`, isolated npm
 * context, safe tar helpers (`ts-archive.py`), tarball packer, and manifest validator.
 */

const crypto = require('node:crypto')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { execFileSync } = require('node:child_process')

const ARCHIVE_PY = path.join(__dirname, 'ts-archive.py')
const TARGET_CATALOG = JSON.parse(fs.readFileSync(path.join(__dirname, 'ts-targets.json'), 'utf8'))
const EXPECTED_REPOSITORY_URL = TARGET_CATALOG.repositoryUrl
const TARGETS_BY_TRIPLE = Object.fromEntries(TARGET_CATALOG.targets.map((t) => [t.triple, t]))
const EXPECTED_TARGETS = TARGET_CATALOG.targets

const SHA256_RE = /^[0-9a-f]{64}$/
const COMMIT_RE = /^[0-9a-f]{40}$/
const SCRUB_ENV_RE = /^(npm_token|node_auth_token|npm_config_|npm_id_token|sigstore_id_token)/i
const SOURCE_MAP_COMMENT_RE = /\r?\n\/\/# sourceMappingURL=[^\r\n]*\s*$/
const SEMVER_RE = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?$/
const NUM_IDENT_RE = /^\d+$/

const REQUIRED_MAIN_FILES = [
  'package/package.json', 'package/native.cjs', 'package/native.generated.d.ts',
  'package/dist/index.js', 'package/dist/index.mjs', 'package/dist/index.d.ts',
  'package/dist/browser.mjs', 'package/dist/browser.d.ts', 'package/dist/extension-dapp.js',
  'package/dist/wasm/package.json', 'package/dist/wasm/bittensor_core_wasm.js',
  'package/dist/wasm/bittensor_core_wasm_bg.js', 'package/dist/wasm/bittensor_core_wasm_bg.wasm',
  'package/README.md', 'package/SHARED_POLICY.md',
]

function parseStrictSemver(v) {
  if (typeof v !== 'string') return null
  const m = SEMVER_RE.exec(v)
  if (!m) return null
  return {
    major: BigInt(m[1]), minor: BigInt(m[2]), patch: BigInt(m[3]),
    prerelease: m[4] ? m[4].split('.').map((id) => (NUM_IDENT_RE.test(id) ? BigInt(id) : id)) : [],
    version: v,
  }
}
const isStrictSemver = (v) => parseStrictSemver(v) !== null
const isStableSemver = (v) => { const p = parseStrictSemver(v); return p !== null && p.prerelease.length === 0 }
const isPrereleaseSemver = (v) => { const p = parseStrictSemver(v); return p !== null && p.prerelease.length > 0 }
function compareSemver(a, b) {
  const pa = parseStrictSemver(a), pb = parseStrictSemver(b)
  if (!pa || !pb) throw new Error(`Cannot compare non-SemVer versions: ${JSON.stringify(a)} vs ${JSON.stringify(b)}`)
  for (const k of ['major', 'minor', 'patch']) {
    if (pa[k] !== pb[k]) return pa[k] < pb[k] ? -1 : 1
  }
  const ap = pa.prerelease, bp = pb.prerelease
  if (ap.length === 0 && bp.length === 0) return 0
  if (ap.length === 0) return 1
  if (bp.length === 0) return -1
  for (let i = 0; i < Math.max(ap.length, bp.length); i += 1) {
    if (i >= ap.length) return -1
    if (i >= bp.length) return 1
    const ai = ap[i], bi = bp[i]
    if (ai === bi) continue
    const an = typeof ai === 'bigint', bn = typeof bi === 'bigint'
    if (an && bn) return ai < bi ? -1 : 1
    if (an !== bn) return an ? -1 : 1
    return ai < bi ? -1 : 1
  }
  return 0
}
function isSemverGte(actual, minimum) {
  if (!isStrictSemver(actual) || !isStrictSemver(minimum)) return false
  return compareSemver(actual, minimum) >= 0
}

function collectErrorText(err) {
  const seen = new Set(), parts = []
  const visit = (v) => {
    if (v == null || (typeof v === 'object' && seen.has(v))) return
    if (typeof v === 'object') seen.add(v)
    if (Array.isArray(v)) { for (const x of v) visit(x); return }
    if (typeof v === 'object') {
      if (typeof v.message === 'string') parts.push(v.message)
      if ('cause' in v) visit(v.cause)
      if (Array.isArray(v.errors)) visit(v.errors)
      if (typeof v.message !== 'string') parts.push(String(v))
      return
    }
    parts.push(String(v))
  }
  visit(err)
  return parts.join('\n')
}

function resolveTargets(pkgJsonPath = null) {
  if (!pkgJsonPath) return EXPECTED_TARGETS
  const triples = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8')).napi?.targets
  if (!Array.isArray(triples) || triples.length === 0) throw new Error(`Missing napi.targets in ${pkgJsonPath}`)
  const seen = new Set()
  const resolved = triples.map((triple) => {
    const target = TARGETS_BY_TRIPLE[triple]
    if (!target) throw new Error(`Unknown napi target triple ${JSON.stringify(triple)} in ${pkgJsonPath}`)
    if (seen.has(triple)) throw new Error(`Duplicate napi target triple ${JSON.stringify(triple)} in ${pkgJsonPath}`)
    seen.add(triple)
    return target
  })
  const missing = EXPECTED_TARGETS.map((t) => t.triple).filter((triple) => !seen.has(triple))
  if (missing.length > 0) {
    throw new Error(`napi.targets in ${pkgJsonPath} is missing expected catalog targets: ${missing.join(', ')}`)
  }
  return resolved
}

function assertOptionalDependencies(pkg, targets, version, label = 'package.json') {
  const platformNames = targets.map((t) => t.name)
  const optDeps = pkg?.optionalDependencies
  if (!optDeps || typeof optDeps !== 'object' || Array.isArray(optDeps)) {
    throw new Error(`${label}: missing optionalDependencies`)
  }
  if (
    JSON.stringify(Object.keys(optDeps).sort()) !== JSON.stringify([...platformNames].sort()) ||
    platformNames.some((p) => optDeps[p] !== version)
  ) {
    throw new Error(`${label}: optionalDependencies mismatch: ${JSON.stringify(optDeps)}`)
  }
}

function inspectPackage(pkgJsonPath, { allowPrivate = false } = {}) {
  const pkg = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8'))
  const isPrivate = pkg?.private === true
  if (isPrivate && !allowPrivate) throw new Error(`${pkgJsonPath} has "private": true`)
  const version = typeof pkg?.version === 'string' ? pkg.version : ''
  if (!isPrivate && !isStableSemver(version)) {
    throw new Error(`TS SDK version in ${pkgJsonPath} is missing or not stable X.Y.Z: ${JSON.stringify(version)}`)
  }
  return { private: isPrivate, version }
}

function readSpecVersion(runtimeLibPath = 'runtime/src/lib.rs') {
  const text = fs.readFileSync(runtimeLibPath, 'utf8')
  const match = /\bspec_version:\s*([0-9]+)\b/.exec(text)
  if (!match) throw new Error(`Could not parse spec_version from ${runtimeLibPath}`)
  return match[1]
}

const packageSpecsFor = (targets = EXPECTED_TARGETS) => [...targets, { name: '@bittensor/sdk', platformArchABI: null }]
const sha256File = (p) => crypto.createHash('sha256').update(fs.readFileSync(p)).digest('hex')
function assertArraysEqual(actual, expected, label) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) throw new Error(`${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`)
}

function commitStagedFiles(stageOutDir, outDir, expectedFilenames) {
  fs.mkdirSync(outDir, { recursive: true })
  const resolvedStage = fs.realpathSync(stageOutDir)
  const resolvedOut = fs.realpathSync(outDir)
  if (resolvedStage === resolvedOut) throw new Error('Stage directory must differ from output directory')
  for (const name of new Set([...expectedFilenames, 'manifest.json'])) {
    if (!name || name.includes('/') || name.includes('\\') || name === '.' || name === '..') {
      throw new Error(`Invalid staged output filename: ${JSON.stringify(name)}`)
    }
    const src = path.join(resolvedStage, name)
    const dst = path.join(resolvedOut, name)
    fs.rmSync(dst, { force: true })
    try {
      fs.renameSync(src, dst)
    } catch (err) {
      if (err && err.code === 'EXDEV') {
        fs.copyFileSync(src, dst)
        fs.rmSync(src, { force: true })
      } else {
        throw err
      }
    }
  }
}

function createIsolatedNpmContext(registry, { prefix = 'bittensor-ts-npm-' } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), prefix))
  const workDir = path.join(root, 'cwd')
  fs.mkdirSync(workDir, { recursive: true })
  const userConfig = path.join(root, 'user.npmrc'), globalConfig = path.join(root, 'global.npmrc')
  const normReg = registry ? registry.replace(/\/+$/, '') : ''
  fs.writeFileSync(userConfig, normReg ? `registry=${normReg}/\n@bittensor:registry=${normReg}/\n` : '', { mode: 0o600 })
  fs.writeFileSync(globalConfig, '', { mode: 0o600 })
  const env = { ...process.env }
  for (const key of Object.keys(env)) if (SCRUB_ENV_RE.test(key)) delete env[key]
  if (normReg) env.NPM_CONFIG_REGISTRY = normReg
  env.NPM_CONFIG_USERCONFIG = userConfig
  env.NPM_CONFIG_GLOBALCONFIG = globalConfig
  return { root, workDir, userConfig, globalConfig, env, cleanup: () => fs.rmSync(root, { recursive: true, force: true }) }
}

const assertSafeTarball = (tgz) => JSON.parse(execFileSync('python3', [ARCHIVE_PY, 'inspect-tar', tgz], { encoding: 'utf8' }))
const readTarballFile = (tgz, member) => execFileSync('python3', [ARCHIVE_PY, 'read-tar', tgz, member], { encoding: 'utf8' })
const extractSafeTarball = (tgz, dest) => execFileSync('python3', [ARCHIVE_PY, 'extract-tar', tgz, dest], { stdio: 'inherit' })

function stripSourceMapComments(distDir) {
  for (const entry of fs.readdirSync(distDir, { withFileTypes: true })) {
    const full = path.join(distDir, entry.name)
    if (entry.isDirectory()) stripSourceMapComments(full)
    else if (/\.(?:m?js|d\.ts)$/.test(entry.name)) {
      const src = fs.readFileSync(full, 'utf8'), stripped = src.replace(SOURCE_MAP_COMMENT_RE, '\n')
      if (stripped !== src) fs.writeFileSync(full, stripped)
    }
  }
}

function assertStrictPublishConfig(pkg, label) {
  const pc = pkg?.publishConfig
  if (!pc || typeof pc !== 'object' || Array.isArray(pc) || JSON.stringify(Object.keys(pc)) !== '["access"]' || pc.access !== 'public') {
    throw new Error(`${label}: publishConfig must strictly be {"access":"public"}, got ${JSON.stringify(pc)}`)
  }
}

function hardenNativeLoader(loaderPath, fromVersion, toVersion, targets = EXPECTED_TARGETS) {
  let source = fs.readFileSync(loaderPath, 'utf8').replaceAll(
    " && process.env.NAPI_RS_ENFORCE_VERSION_CHECK && process.env.NAPI_RS_ENFORCE_VERSION_CHECK !== '0'", '',
  )
  if (fromVersion !== toVersion) {
    const checkNeedle = `bindingPackageVersion !== '${fromVersion}'`, msgNeedle = `expected ${fromVersion} but got`
    if (!source.includes(checkNeedle) || !source.includes(msgNeedle)) throw new Error(`native.cjs is missing expected version checks for ${fromVersion}`)
    source = source.replaceAll(checkNeedle, `bindingPackageVersion !== '${toVersion}'`).replaceAll(msgNeedle, `expected ${toVersion} but got`)
  }
  if (source.includes('NAPI_RS_ENFORCE_VERSION_CHECK')) throw new Error('native.cjs still gates version check on NAPI_RS_ENFORCE_VERSION_CHECK')
  const matches = source.split(`bindingPackageVersion !== '${toVersion}'`).length - 1
  if (matches < targets.length) throw new Error(`native.cjs has ${matches} version checks for ${toVersion}, expected >= ${targets.length}`)
  fs.writeFileSync(loaderPath, source)
}

function verifyTarball(tarballPath, spec, version, { expectLicense = false, checkMainFiles = false, targets = EXPECTED_TARGETS } = {}) {
  const base = path.basename(tarballPath), entries = assertSafeTarball(tarballPath), entrySet = new Set(entries)
  const pkg = JSON.parse(readTarballFile(tarballPath, 'package/package.json'))
  const platformNames = targets.map((t) => t.name)
  if (pkg.name !== spec.name || pkg.version !== version) throw new Error(`${base}: metadata ${pkg.name}@${pkg.version} != ${spec.name}@${version}`)
  if (pkg.private) throw new Error(`${base}: package must not have private: true`)
  assertStrictPublishConfig(pkg, base)
  if (pkg.repository?.url !== EXPECTED_REPOSITORY_URL) throw new Error(`${base}: unexpected repository.url ${JSON.stringify(pkg.repository)}`)
  if (expectLicense && !entrySet.has('package/LICENSE')) throw new Error(`${base}: missing package/LICENSE`)

  if (spec.name === '@bittensor/sdk') {
    if (checkMainFiles) {
      for (const req of REQUIRED_MAIN_FILES) if (!entrySet.has(req)) throw new Error(`${base}: missing required entry ${req}`)
      if (JSON.stringify(JSON.parse(readTarballFile(tarballPath, 'package/dist/wasm/package.json'))) !== '{"type":"module"}') {
        throw new Error(`${base}: dist/wasm/package.json must be {"type":"module"}`)
      }
      for (const rel of ['package/dist/index.js', 'package/dist/index.d.ts', 'package/dist/browser.mjs', 'package/dist/browser.d.ts']) {
        if (readTarballFile(tarballPath, rel).includes('sourceMappingURL=')) throw new Error(`${base}: ${rel} must not contain dangling sourceMappingURL comments`)
      }
    }
    const stray = entries.filter((e) => e.endsWith('.node') || e.endsWith('.map'))
    if (stray.length > 0) throw new Error(`${base}: must not bundle .node/.map files: ${stray.join(', ')}`)
    assertOptionalDependencies(pkg, targets, version, base)
    const loader = readTarballFile(tarballPath, 'package/native.cjs')
    if (loader.includes('NAPI_RS_ENFORCE_VERSION_CHECK')) throw new Error(`${base}: package/native.cjs must enforce version checks unconditionally`)
    if (!loader.includes(`bindingPackageVersion !== '${version}'`) || !loader.includes(`expected ${version} but got`)) {
      throw new Error(`${base}: package/native.cjs missing version check for ${version}`)
    }
    for (const p of platformNames) if (!loader.includes(p)) throw new Error(`${base}: package/native.cjs missing reference to ${p}`)
  } else {
    const bin = `bittensor_sdk.${spec.platformArchABI}.node`
    for (const req of ['package/package.json', 'package/README.md', `package/${bin}`]) {
      if (!entrySet.has(req)) throw new Error(`${base}: missing required entry ${req}`)
    }
    if (pkg.main !== bin || pkg.license !== 'Apache-2.0' || pkg.engines?.node !== '>=22') {
      throw new Error(`${base}: invalid platform package metadata (main/license/engines)`)
    }
    assertArraysEqual(pkg.os, spec.os, `${spec.name} os`)
    assertArraysEqual(pkg.cpu, spec.cpu, `${spec.name} cpu`)
    if (spec.libc) assertArraysEqual(pkg.libc, spec.libc, `${spec.name} libc`)
    else if (pkg.libc !== undefined) throw new Error(`${spec.name} libc must be undefined`)
  }
}

function packDirectory(pkgDir, outDir) {
  const stdout = execFileSync('npm', ['pack', '--ignore-scripts', '--json', '--pack-destination', outDir], { cwd: pkgDir, encoding: 'utf8' })
  const parsed = JSON.parse(stdout)
  if (!Array.isArray(parsed) || parsed.length !== 1 || typeof parsed[0]?.filename !== 'string') {
    throw new Error(`Unexpected npm pack --json output from ${pkgDir}: ${stdout}`)
  }
  return path.join(outDir, parsed[0].filename)
}

function packAndRecord(pkgDir, outDir, spec, version, opts = {}) {
  const tgz = packDirectory(pkgDir, outDir)
  verifyTarball(tgz, spec, version, { checkMainFiles: spec.name === '@bittensor/sdk', ...opts })
  return { name: spec.name, version, platformArchABI: spec.platformArchABI, filename: path.basename(tgz), sha256: sha256File(tgz), bytes: fs.statSync(tgz).size }
}

function writeManifest(outDir, { version, sourceCommit = null, workflowCommit = null, packages }) {
  const manifest = { schema: 1, version, ...(sourceCommit ? { sourceCommit } : {}), ...(workflowCommit ? { workflowCommit } : {}), packages }
  fs.writeFileSync(path.join(outDir, 'manifest.json'), `${JSON.stringify(manifest, null, 2)}\n`)
  return manifest
}

function verifyManifestAndTarballs(
  distDir,
  {
    expectedVersion = null, expectedManifestSha256 = null, expectedSourceCommit = null,
    expectLicense = false, targets = EXPECTED_TARGETS, skipTarballInspect = false, onlyPackage = null,
  } = {},
) {
  if (skipTarballInspect && expectedManifestSha256 == null) {
    throw new Error('skipTarballInspect requires expectedManifestSha256')
  }
  const resolvedDist = path.resolve(distDir)
  if (fs.existsSync(path.join(resolvedDist, '.npmrc'))) throw new Error(`Refusing to use ${resolvedDist}: unexpected .npmrc found`)
  const manifestPath = path.join(resolvedDist, 'manifest.json')
  if (expectedManifestSha256 != null) {
    if (!SHA256_RE.test(expectedManifestSha256)) throw new Error(`Invalid expectedManifestSha256: ${expectedManifestSha256}`)
    const actual = sha256File(manifestPath)
    if (actual !== expectedManifestSha256) throw new Error(`manifest.json SHA-256 mismatch: expected ${expectedManifestSha256}, got ${actual}`)
  }
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'))
  if (manifest.schema !== 1 || !Array.isArray(manifest.packages)) throw new Error('Invalid manifest.json')
  if (expectedVersion != null && manifest.version !== expectedVersion) throw new Error(`manifest.json version ${manifest.version} != expected ${expectedVersion}`)
  if (manifest.sourceCommit != null && !COMMIT_RE.test(manifest.sourceCommit)) throw new Error(`Invalid manifest.json sourceCommit: ${manifest.sourceCommit}`)
  if (expectedSourceCommit != null && manifest.sourceCommit !== expectedSourceCommit) {
    throw new Error(`manifest.json sourceCommit ${manifest.sourceCommit ?? 'missing'} != expected ${expectedSourceCommit}`)
  }
  const specs = packageSpecsFor(targets)
  if (manifest.packages.some((p) => !p || typeof p !== 'object' || Array.isArray(p))) throw new Error('Invalid manifest.json package entry')
  assertArraysEqual(manifest.packages.map((p) => p.name), specs.map((s) => s.name), 'manifest.json package order')
  for (let i = 0; i < manifest.packages.length; i += 1) {
    const entry = manifest.packages[i], spec = specs[i]
    if (entry.version !== manifest.version || entry.platformArchABI !== spec.platformArchABI) throw new Error(`manifest entry ${entry.name} version/ABI mismatch`)
    if (typeof entry.filename !== 'string' || !entry.filename || entry.filename.includes('/') || entry.filename.includes('\\') || entry.filename === '.' || entry.filename === '..') {
      throw new Error(`Invalid filename in manifest: ${JSON.stringify(entry.filename)}`)
    }
    if (typeof entry.bytes !== 'number' || !Number.isInteger(entry.bytes) || entry.bytes < 0) {
      throw new Error(`Invalid bytes in manifest for ${entry.name}: ${JSON.stringify(entry.bytes)}`)
    }
    if (typeof entry.sha256 !== 'string' || !SHA256_RE.test(entry.sha256)) {
      throw new Error(`Invalid sha256 in manifest for ${entry.name}: ${JSON.stringify(entry.sha256)}`)
    }
    const tgzPath = path.join(resolvedDist, entry.filename)
    if (path.dirname(tgzPath) !== resolvedDist) throw new Error(`Manifest filename escapes directory: ${entry.filename}`)
    const stat = fs.lstatSync(tgzPath)
    if (!stat.isFile()) throw new Error(`Refusing non-regular tarball file (e.g. symlink): ${entry.filename}`)
    if (entry.bytes !== stat.size) throw new Error(`Size mismatch for ${entry.filename}: manifest=${entry.bytes}, actual=${stat.size}`)
    if (onlyPackage != null && entry.name !== onlyPackage) continue
    const sha = sha256File(tgzPath)
    if (entry.sha256 !== sha) throw new Error(`Checksum mismatch for ${entry.filename}: ${sha} != ${entry.sha256}`)
    if (!skipTarballInspect) {
      verifyTarball(tgzPath, spec, manifest.version, { expectLicense, checkMainFiles: spec.name === '@bittensor/sdk', targets })
    }
  }
  return manifest
}

function runCli(argv) {
  const [cmd, ...rest] = argv
  if (cmd === 'semver') {
    const [op, a, b] = rest
    if (op === 'stable') process.exit(isStableSemver(a) ? 0 : 1)
    if (op === 'valid') process.exit(isStrictSemver(a) ? 0 : 1)
    if (op === 'prerelease') process.exit(isPrereleaseSemver(a) ? 0 : 1)
    if (op === 'compare') { console.log(compareSemver(a, b)); return }
    if (op === 'gte') process.exit(isSemverGte(a, b) ? 0 : 1)
    throw new Error(`Unknown semver op: ${op}`)
  }
  if (cmd === 'sha256') {
    if (rest.length !== 1 || !rest[0]) throw new Error('Usage: ts-dist-lib.cjs sha256 <file>')
    console.log(sha256File(rest[0]))
    return
  }
  if (cmd === 'inspect-package') {
    const allowPrivate = rest.includes('--allow-private')
    const pkgPath = rest.find((a) => !a.startsWith('--'))
    if (!pkgPath) throw new Error('Usage: ts-dist-lib.cjs inspect-package <package.json> [--allow-private]')
    console.log(JSON.stringify(inspectPackage(pkgPath, { allowPrivate })))
    return
  }
  if (cmd === 'spec-version') {
    console.log(readSpecVersion(rest[0] || 'runtime/src/lib.rs'))
    return
  }
  if (cmd === 'targets') {
    const idx = rest.indexOf('--package-json')
    const targets = resolveTargets(idx >= 0 ? rest[idx + 1] : null)
    const platformPackages = targets.map((t) => t.name)
    console.log(JSON.stringify({ targets, platformPackages, packages: [...platformPackages, '@bittensor/sdk'] }))
    return
  }
  if (cmd === 'verify-manifest') {
    const { values } = require('node:util').parseArgs({
      args: rest, strict: true, allowPositionals: false,
      options: {
        'dist-dir': { type: 'string' }, 'expected-version': { type: 'string' }, 'expected-source-commit': { type: 'string' },
        'expected-manifest-sha256': { type: 'string' }, 'package-json': { type: 'string' }, 'only-package': { type: 'string' },
        'expect-license': { type: 'boolean', default: false }, 'skip-tarball-inspect': { type: 'boolean', default: false },
      },
    })
    console.log(JSON.stringify(verifyManifestAndTarballs(values['dist-dir'], {
      expectedVersion: values['expected-version'] ?? null, expectedSourceCommit: values['expected-source-commit'] ?? null,
      expectedManifestSha256: values['expected-manifest-sha256'] ?? null, expectLicense: values['expect-license'],
      targets: resolveTargets(values['package-json'] ?? null), skipTarballInspect: values['skip-tarball-inspect'],
      onlyPackage: values['only-package'] ?? null,
    })))
    return
  }
  throw new Error('Usage: ts-dist-lib.cjs <semver|sha256|inspect-package|spec-version|targets|verify-manifest> ...')
}

if (require.main === module) {
  try { runCli(process.argv.slice(2)) }
  catch (err) { console.error(err instanceof Error ? err.message : err); process.exit(2) }
}

module.exports = {
  COMMIT_RE, EXPECTED_REPOSITORY_URL, EXPECTED_TARGETS, REQUIRED_MAIN_FILES, SHA256_RE,
  assertArraysEqual, assertOptionalDependencies, assertSafeTarball, assertStrictPublishConfig,
  collectErrorText, commitStagedFiles, compareSemver, createIsolatedNpmContext, extractSafeTarball,
  hardenNativeLoader, inspectPackage, isPrereleaseSemver, isSemverGte, isStableSemver, isStrictSemver,
  packAndRecord, packDirectory, packageSpecsFor, parseStrictSemver, readSpecVersion, readTarballFile,
  resolveTargets, sha256File, stripSourceMapComments, verifyManifestAndTarballs, verifyTarball, writeManifest,
}
