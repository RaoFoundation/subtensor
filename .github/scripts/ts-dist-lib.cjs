'use strict'

/**
 * Shared target catalog, isolated npm context, tarball/manifest validators,
 * and manifest writer for all TypeScript SDK npm release scripts.
 */

const crypto = require('node:crypto')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { execFileSync } = require('node:child_process')

const TARGET_CATALOG = JSON.parse(fs.readFileSync(path.join(__dirname, 'ts-targets.json'), 'utf8'))
const EXPECTED_REPOSITORY_URL = TARGET_CATALOG.repositoryUrl
const TARGETS_BY_TRIPLE = Object.fromEntries(TARGET_CATALOG.targets.map((t) => [t.triple, t]))
const EXPECTED_TARGETS = TARGET_CATALOG.targets

const PRERELEASE_ID = '(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)'
const STABLE_SEMVER_RE = /^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$/
const PRERELEASE_RE = new RegExp(
  `^(?:0|[1-9][0-9]*)\\.(?:0|[1-9][0-9]*)\\.(?:0|[1-9][0-9]*)-${PRERELEASE_ID}(?:\\.${PRERELEASE_ID})*$`,
)
const SEMVER_RE = new RegExp(
  `^(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)(?:-(${PRERELEASE_ID}(?:\\.${PRERELEASE_ID})*))?$`,
)
const SHA256_RE = /^[0-9a-f]{64}$/
const COMMIT_RE = /^[0-9a-f]{40}$/
const SCRUB_ENV_RE = /^(npm_token|node_auth_token|npm_config_|npm_id_token|sigstore_id_token)/i

const REQUIRED_MAIN_FILES = [
  'package/package.json',
  'package/native.cjs',
  'package/native.generated.d.ts',
  'package/dist/index.js',
  'package/dist/index.mjs',
  'package/dist/index.d.ts',
  'package/dist/browser.mjs',
  'package/dist/browser.d.ts',
  'package/dist/extension-dapp.js',
  'package/dist/wasm/package.json',
  'package/dist/wasm/bittensor_core_wasm.js',
  'package/dist/wasm/bittensor_core_wasm_bg.js',
  'package/dist/wasm/bittensor_core_wasm_bg.wasm',
  'package/README.md',
  'package/SHARED_POLICY.md',
]

function resolveTargets(pkgJsonPath = null) {
  if (!pkgJsonPath) return EXPECTED_TARGETS
  const pkg = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8'))
  const triples = pkg.napi?.targets
  if (!Array.isArray(triples) || triples.length === 0) {
    throw new Error(`Missing napi.targets in ${pkgJsonPath}`)
  }
  return triples.map((triple) => {
    const target = TARGETS_BY_TRIPLE[triple]
    if (!target) throw new Error(`Unknown napi target triple ${JSON.stringify(triple)} in ${pkgJsonPath}`)
    return target
  })
}

function packageSpecsFor(targets = EXPECTED_TARGETS) {
  return [...targets, { name: '@bittensor/sdk', platformArchABI: null }]
}

const sha256File = (p) => crypto.createHash('sha256').update(fs.readFileSync(p)).digest('hex')

function assertArraysEqual(actual, expected, label) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error(`${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`)
  }
}

function cleanOutDir(outDir) {
  fs.mkdirSync(outDir, { recursive: true })
  for (const name of fs.readdirSync(outDir)) {
    if (name === 'manifest.json' || name.endsWith('.tgz')) {
      fs.rmSync(path.join(outDir, name), { force: true })
    }
  }
}

function createIsolatedNpmContext(registry, { prefix = 'bittensor-ts-npm-' } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), prefix))
  const workDir = path.join(root, 'cwd')
  fs.mkdirSync(workDir, { recursive: true })
  const userConfig = path.join(root, 'user.npmrc')
  const globalConfig = path.join(root, 'global.npmrc')
  const regLine = registry ? `registry=${registry.replace(/\/+$/, '')}/\n@bittensor:registry=${registry.replace(/\/+$/, '')}/\n` : ''
  fs.writeFileSync(userConfig, regLine, { mode: 0o600 })
  fs.writeFileSync(globalConfig, '', { mode: 0o600 })
  const env = { ...process.env }
  for (const key of Object.keys(env)) {
    if (SCRUB_ENV_RE.test(key)) delete env[key]
  }
  if (registry) env.NPM_CONFIG_REGISTRY = registry.replace(/\/+$/, '')
  env.NPM_CONFIG_USERCONFIG = userConfig
  env.NPM_CONFIG_GLOBALCONFIG = globalConfig
  return {
    root,
    workDir,
    userConfig,
    globalConfig,
    env,
    cleanup: () => fs.rmSync(root, { recursive: true, force: true }),
  }
}

// Single structured tarfile pass (handles PAX/GNU headers, links, duplicates, paths).
const _INSPECT_TAR_PY = `
import json, sys, tarfile
out = []
with tarfile.open(sys.argv[1], "r:gz") as tf:
    for m in tf.getmembers():
        if m.issym() or m.islnk() or not (m.isreg() or m.isdir()):
            sys.exit(f"Refusing non-regular tar entry: {m.name}")
        out.append(m.name)
print(json.dumps(out))
`

function assertSafeTarball(tarballPath) {
  const base = path.basename(tarballPath)
  const rawEntries = JSON.parse(execFileSync('python3', ['-c', _INSPECT_TAR_PY, tarballPath], { encoding: 'utf8' }))
  const seen = new Set()
  const normalized = []
  for (const entry of rawEntries) {
    if (entry.startsWith('/') || entry.includes('\\') || entry.includes('\0')) {
      throw new Error(`Refusing unsafe tar path in ${base}: ${entry}`)
    }
    const stripped = entry.replace(/^\.\//, '').replace(/\/+$/, '')
    const segments = stripped.split('/').filter(Boolean)
    if (segments.length === 0 || segments.includes('..') || segments.includes('.') || segments[0] !== 'package') {
      throw new Error(`Refusing tar path outside package/ in ${base}: ${entry}`)
    }
    if (segments[segments.length - 1].toLowerCase() === '.npmrc') {
      throw new Error(`Refusing .npmrc inside tarball ${base}: ${entry}`)
    }
    const norm = segments.join('/')
    if (seen.has(norm)) throw new Error(`Refusing duplicate tar entry in ${base}: ${norm}`)
    seen.add(norm)
    normalized.push(norm)
  }
  return normalized
}

function readTarballFile(tarballPath, memberPath) {
  return execFileSync('tar', ['-xOzf', tarballPath, memberPath], { encoding: 'utf8' })
}

function assertStrictPublishConfig(pkg, label) {
  const pc = pkg?.publishConfig
  if (!pc || typeof pc !== 'object' || Array.isArray(pc) || JSON.stringify(Object.keys(pc)) !== '["access"]' || pc.access !== 'public') {
    throw new Error(`${label}: publishConfig must strictly be {"access":"public"}, got ${JSON.stringify(pc)}`)
  }
}

function hardenNativeLoader(loaderPath, fromVersion, toVersion, targets = EXPECTED_TARGETS) {
  let source = fs.readFileSync(loaderPath, 'utf8')
  source = source.replaceAll(
    " && process.env.NAPI_RS_ENFORCE_VERSION_CHECK && process.env.NAPI_RS_ENFORCE_VERSION_CHECK !== '0'",
    '',
  )
  if (fromVersion !== toVersion) {
    const checkNeedle = `bindingPackageVersion !== '${fromVersion}'`
    const msgNeedle = `expected ${fromVersion} but got`
    if (!source.includes(checkNeedle) || !source.includes(msgNeedle)) {
      throw new Error(`native.cjs is missing expected version checks for ${fromVersion}`)
    }
    source = source
      .replaceAll(checkNeedle, `bindingPackageVersion !== '${toVersion}'`)
      .replaceAll(msgNeedle, `expected ${toVersion} but got`)
  }
  if (source.includes('NAPI_RS_ENFORCE_VERSION_CHECK')) {
    throw new Error('native.cjs still gates version check on NAPI_RS_ENFORCE_VERSION_CHECK')
  }
  const checkMatches = source.split(`bindingPackageVersion !== '${toVersion}'`).length - 1
  if (checkMatches < targets.length) {
    throw new Error(`native.cjs has ${checkMatches} version checks for ${toVersion}, expected >= ${targets.length}`)
  }
  fs.writeFileSync(loaderPath, source)
}

function verifyTarball(tarballPath, spec, version, { expectLicense = false, checkMainFiles = false, targets = EXPECTED_TARGETS } = {}) {
  const base = path.basename(tarballPath)
  const entries = assertSafeTarball(tarballPath)
  const entrySet = new Set(entries)
  const pkg = JSON.parse(readTarballFile(tarballPath, 'package/package.json'))
  const platformNames = targets.map((t) => t.name)

  if (pkg.name !== spec.name || pkg.version !== version) {
    throw new Error(`${base}: metadata ${pkg.name}@${pkg.version} != ${spec.name}@${version}`)
  }
  if (pkg.private) throw new Error(`${base}: package must not have private: true`)
  assertStrictPublishConfig(pkg, base)
  if (pkg.repository?.url !== EXPECTED_REPOSITORY_URL) {
    throw new Error(`${base}: unexpected repository.url ${JSON.stringify(pkg.repository)}`)
  }
  if (expectLicense && !entrySet.has('package/LICENSE')) throw new Error(`${base}: missing package/LICENSE`)

  if (spec.name === '@bittensor/sdk') {
    if (checkMainFiles) {
      for (const req of REQUIRED_MAIN_FILES) {
        if (!entrySet.has(req)) throw new Error(`${base}: missing required entry ${req}`)
      }
      const wasmPkg = JSON.parse(readTarballFile(tarballPath, 'package/dist/wasm/package.json'))
      if (JSON.stringify(wasmPkg) !== '{"type":"module"}') {
        throw new Error(`${base}: dist/wasm/package.json must be {"type":"module"}`)
      }
    }
    const stray = entries.filter((e) => e.endsWith('.node') || e.endsWith('.map'))
    if (stray.length > 0) throw new Error(`${base}: must not bundle .node/.map files: ${stray.join(', ')}`)
    const optDeps = pkg.optionalDependencies ?? {}
    if (
      JSON.stringify(Object.keys(optDeps).sort()) !== JSON.stringify([...platformNames].sort()) ||
      platformNames.some((p) => optDeps[p] !== version)
    ) {
      throw new Error(`${base}: optionalDependencies mismatch: ${JSON.stringify(optDeps)}`)
    }
    const loader = readTarballFile(tarballPath, 'package/native.cjs')
    if (loader.includes('NAPI_RS_ENFORCE_VERSION_CHECK')) {
      throw new Error(`${base}: package/native.cjs must enforce version checks unconditionally`)
    }
    if (!loader.includes(`bindingPackageVersion !== '${version}'`) || !loader.includes(`expected ${version} but got`)) {
      throw new Error(`${base}: package/native.cjs missing version check for ${version}`)
    }
    for (const p of platformNames) {
      if (!loader.includes(p)) throw new Error(`${base}: package/native.cjs missing reference to ${p}`)
    }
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

function writeManifest(outDir, { version, sourceCommit = null, workflowCommit = null, packages }) {
  const manifest = {
    schema: 1,
    version,
    ...(sourceCommit ? { sourceCommit } : {}),
    ...(workflowCommit ? { workflowCommit } : {}),
    packages,
  }
  fs.writeFileSync(path.join(outDir, 'manifest.json'), `${JSON.stringify(manifest, null, 2)}\n`)
  return manifest
}

function verifyManifestAndTarballs(
  distDir,
  {
    expectedVersion = null,
    expectedManifestSha256 = null,
    expectedSourceCommit = null,
    expectLicense = false,
    targets = EXPECTED_TARGETS,
  } = {},
) {
  if (fs.existsSync(path.join(distDir, '.npmrc'))) {
    throw new Error(`Refusing to use ${distDir}: unexpected .npmrc found`)
  }
  const manifestPath = path.join(distDir, 'manifest.json')
  if (expectedManifestSha256 != null) {
    const actual = sha256File(manifestPath)
    if (actual !== expectedManifestSha256) {
      throw new Error(`manifest.json SHA-256 mismatch: expected ${expectedManifestSha256}, got ${actual}`)
    }
  }
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'))
  if (manifest.schema !== 1 || !Array.isArray(manifest.packages)) throw new Error('Invalid manifest.json')
  if (expectedVersion != null && manifest.version !== expectedVersion) {
    throw new Error(`manifest.json version ${manifest.version} != expected ${expectedVersion}`)
  }
  if (manifest.sourceCommit != null && !COMMIT_RE.test(manifest.sourceCommit)) {
    throw new Error(`Invalid manifest.json sourceCommit: ${manifest.sourceCommit}`)
  }
  if (expectedSourceCommit != null && manifest.sourceCommit !== expectedSourceCommit) {
    throw new Error(`manifest.json sourceCommit ${manifest.sourceCommit ?? 'missing'} != expected ${expectedSourceCommit}`)
  }
  const specs = packageSpecsFor(targets)
  assertArraysEqual(manifest.packages.map((p) => p.name), specs.map((s) => s.name), 'manifest.json package order')

  for (let i = 0; i < manifest.packages.length; i += 1) {
    const entry = manifest.packages[i]
    const spec = specs[i]
    if (entry.version !== manifest.version || entry.platformArchABI !== spec.platformArchABI) {
      throw new Error(`manifest entry ${entry.name} version/ABI mismatch`)
    }
    if (typeof entry.filename !== 'string' || !entry.filename || entry.filename.includes('/') || entry.filename.includes('\\')) {
      throw new Error(`Invalid filename in manifest: ${JSON.stringify(entry.filename)}`)
    }
    const tgzPath = path.join(distDir, entry.filename)
    if (path.dirname(tgzPath) !== distDir) throw new Error(`Manifest filename escapes directory: ${entry.filename}`)
    const stat = fs.lstatSync(tgzPath)
    if (!stat.isFile()) throw new Error(`Refusing non-regular tarball file (e.g. symlink): ${entry.filename}`)
    if (entry.bytes !== stat.size) {
      throw new Error(`Size mismatch for ${entry.filename}: manifest=${entry.bytes}, actual=${stat.size}`)
    }
    const sha = sha256File(tgzPath)
    if (entry.sha256 !== sha) throw new Error(`Checksum mismatch for ${entry.filename}: ${sha} != ${entry.sha256}`)
    verifyTarball(tgzPath, spec, manifest.version, { expectLicense, checkMainFiles: spec.name === '@bittensor/sdk', targets })
  }
  return manifest
}

function packDirectory(pkgDir, outDir) {
  const stdout = execFileSync(
    'npm',
    ['pack', '--ignore-scripts', '--json', '--pack-destination', outDir],
    { cwd: pkgDir, encoding: 'utf8' },
  )
  const parsed = JSON.parse(stdout)
  if (!Array.isArray(parsed) || parsed.length !== 1 || typeof parsed[0]?.filename !== 'string') {
    throw new Error(`Unexpected npm pack --json output from ${pkgDir}: ${stdout}`)
  }
  return path.join(outDir, parsed[0].filename)
}

module.exports = {
  COMMIT_RE,
  EXPECTED_REPOSITORY_URL,
  EXPECTED_TARGETS,
  PRERELEASE_RE,
  REQUIRED_MAIN_FILES,
  SEMVER_RE,
  SHA256_RE,
  STABLE_SEMVER_RE,
  assertArraysEqual,
  assertSafeTarball,
  assertStrictPublishConfig,
  cleanOutDir,
  createIsolatedNpmContext,
  hardenNativeLoader,
  packDirectory,
  packageSpecsFor,
  readTarballFile,
  resolveTargets,
  sha256File,
  verifyManifestAndTarballs,
  verifyTarball,
  writeManifest,
}
