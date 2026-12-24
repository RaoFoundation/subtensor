'use strict'

/**
 * Shared constants and integrity/tarball validators for the TypeScript SDK
 * npm release scripts (`prepare-ts-dist.cjs`, `relabel-ts-dist.cjs`,
 * `publish-ts-npm.cjs`, `smoke-test-ts-tarballs.cjs`).
 */

const crypto = require('node:crypto')
const fs = require('node:fs')
const path = require('node:path')
const { execFileSync } = require('node:child_process')

const PRERELEASE_ID = '(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)'
const STABLE_SEMVER_RE = /^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$/
const PRERELEASE_RE = new RegExp(
  `^(?:0|[1-9][0-9]*)\\.(?:0|[1-9][0-9]*)\\.(?:0|[1-9][0-9]*)-${PRERELEASE_ID}(?:\\.${PRERELEASE_ID})*$`,
)
const SEMVER_RE = new RegExp(
  `^(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)(?:-(${PRERELEASE_ID}(?:\\.${PRERELEASE_ID})*))?$`,
)
const SHA256_RE = /^[0-9a-f]{64}$/i
const COMMIT_RE = /^[0-9a-f]{40}$/i
const EXPECTED_REPOSITORY_URL = 'git+https://github.com/RaoFoundation/subtensor.git'

const TARGET_METADATA_BY_TRIPLE = {
  'x86_64-unknown-linux-gnu': {
    triple: 'x86_64-unknown-linux-gnu',
    platformArchABI: 'linux-x64-gnu',
    name: '@bittensor/sdk-linux-x64-gnu',
    os: ['linux'],
    cpu: ['x64'],
    libc: ['glibc'],
  },
  'aarch64-unknown-linux-gnu': {
    triple: 'aarch64-unknown-linux-gnu',
    platformArchABI: 'linux-arm64-gnu',
    name: '@bittensor/sdk-linux-arm64-gnu',
    os: ['linux'],
    cpu: ['arm64'],
    libc: ['glibc'],
  },
  'aarch64-apple-darwin': {
    triple: 'aarch64-apple-darwin',
    platformArchABI: 'darwin-arm64',
    name: '@bittensor/sdk-darwin-arm64',
    os: ['darwin'],
    cpu: ['arm64'],
    libc: undefined,
  },
  'x86_64-apple-darwin': {
    triple: 'x86_64-apple-darwin',
    platformArchABI: 'darwin-x64',
    name: '@bittensor/sdk-darwin-x64',
    os: ['darwin'],
    cpu: ['x64'],
    libc: undefined,
  },
}

function loadExpectedTargets() {
  const pkgPath = path.resolve(__dirname, '../../sdk/bittensor-ts/package.json')
  const triples = fs.existsSync(pkgPath)
    ? JSON.parse(fs.readFileSync(pkgPath, 'utf8')).napi?.targets
    : Object.keys(TARGET_METADATA_BY_TRIPLE)
  if (!Array.isArray(triples) || triples.length === 0) {
    throw new Error(`Missing napi.targets in ${pkgPath}`)
  }
  return triples.map((t) => {
    const meta = TARGET_METADATA_BY_TRIPLE[t]
    if (!meta) throw new Error(`Unsupported napi target triple: ${t}`)
    return meta
  })
}

const EXPECTED_TARGETS = loadExpectedTargets()

const EXPECTED_PACKAGES = [
  ...EXPECTED_TARGETS,
  { name: '@bittensor/sdk', platformArchABI: null, os: undefined, cpu: undefined, libc: undefined },
]
const EXPECTED_ORDER = EXPECTED_PACKAGES.map((p) => p.name)
const PLATFORM_NAMES = EXPECTED_TARGETS.map((t) => t.name)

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

function sha256File(filePath) {
  return crypto.createHash('sha256').update(fs.readFileSync(filePath)).digest('hex')
}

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

function readTarballFile(tarballPath, memberPath) {
  return execFileSync('tar', ['-xOzf', tarballPath, memberPath], { encoding: 'utf8' })
}

function assertSafeTarball(tarballPath) {
  const base = path.basename(tarballPath)
  const verbose = execFileSync('tar', ['-tvzf', tarballPath], { encoding: 'utf8' })
    .split('\n')
    .filter(Boolean)
  for (const line of verbose) {
    if (line[0] !== '-' && line[0] !== 'd') {
      throw new Error(`Refusing non-regular tar entry in ${base}: ${line}`)
    }
  }
  const rawEntries = execFileSync('tar', ['-tzf', tarballPath], { encoding: 'utf8' })
    .split('\n')
    .map((l) => l.replace(/\r$/, ''))
    .filter(Boolean)
  const seen = new Set()
  const normalizedEntries = []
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
    if (seen.has(norm)) {
      throw new Error(`Refusing duplicate tar entry in ${base}: ${norm}`)
    }
    seen.add(norm)
    normalizedEntries.push(norm)
  }
  return normalizedEntries
}

function assertStrictPublishConfig(pkg, label) {
  const pc = pkg?.publishConfig
  if (
    !pc ||
    typeof pc !== 'object' ||
    Array.isArray(pc) ||
    JSON.stringify(Object.keys(pc)) !== '["access"]' ||
    pc.access !== 'public'
  ) {
    throw new Error(
      `${label}: publishConfig must strictly be {"access":"public"}, got ${JSON.stringify(pc)}`,
    )
  }
}

function verifyTarball(tarballPath, spec, version, { expectLicense = false, checkMainFiles = false } = {}) {
  const base = path.basename(tarballPath)
  const entries = assertSafeTarball(tarballPath)
  const entrySet = new Set(entries)
  const pkg = JSON.parse(readTarballFile(tarballPath, 'package/package.json'))

  if (pkg.name !== spec.name || pkg.version !== version) {
    throw new Error(`${base}: metadata ${pkg.name}@${pkg.version} != ${spec.name}@${version}`)
  }
  if (pkg.private) {
    throw new Error(`${base}: package must not have private: true`)
  }
  assertStrictPublishConfig(pkg, base)
  if (pkg.repository?.url !== EXPECTED_REPOSITORY_URL) {
    throw new Error(`${base}: unexpected repository.url ${JSON.stringify(pkg.repository)}`)
  }
  if (expectLicense && !entrySet.has('package/LICENSE')) {
    throw new Error(`${base}: missing package/LICENSE`)
  }

  if (spec.name === '@bittensor/sdk') {
    if (checkMainFiles) {
      for (const req of REQUIRED_MAIN_FILES) {
        if (!entrySet.has(req)) throw new Error(`${base}: missing required entry ${req}`)
      }
      const wasmPkg = JSON.parse(readTarballFile(tarballPath, 'package/dist/wasm/package.json'))
      if (JSON.stringify(wasmPkg) !== '{"type":"module"}') {
        throw new Error(`${base}: dist/wasm/package.json must be {"type":"module"}, got ${JSON.stringify(wasmPkg)}`)
      }
    }
    const strayNode = entries.filter((e) => e.endsWith('.node'))
    if (strayNode.length > 0) {
      throw new Error(`${base}: must not bundle .node binaries: ${strayNode.join(', ')}`)
    }
    const strayMaps = entries.filter((e) => e.endsWith('.map'))
    if (strayMaps.length > 0) {
      throw new Error(`${base}: must not bundle .map files: ${strayMaps.join(', ')}`)
    }
    const optDeps = pkg.optionalDependencies ?? {}
    if (
      JSON.stringify(Object.keys(optDeps).sort()) !== JSON.stringify([...PLATFORM_NAMES].sort()) ||
      PLATFORM_NAMES.some((p) => optDeps[p] !== version)
    ) {
      throw new Error(`${base}: optionalDependencies mismatch: ${JSON.stringify(optDeps)}`)
    }
    const loader = readTarballFile(tarballPath, 'package/native.cjs')
    if (!loader.includes(`bindingPackageVersion !== '${version}'`)) {
      throw new Error(`${base}: package/native.cjs missing version check for ${version}`)
    }
    if (!loader.includes(`expected ${version} but got`)) {
      throw new Error(`${base}: package/native.cjs missing version error message for ${version}`)
    }
    for (const p of PLATFORM_NAMES) {
      if (!loader.includes(p)) throw new Error(`${base}: package/native.cjs missing reference to ${p}`)
    }
  } else {
    const binaryFile = `bittensor_sdk.${spec.platformArchABI}.node`
    for (const req of ['package/package.json', 'package/README.md', `package/${binaryFile}`]) {
      if (!entrySet.has(req)) throw new Error(`${base}: missing required entry ${req}`)
    }
    if (pkg.main !== binaryFile) throw new Error(`${base}: main=${pkg.main}, expected ${binaryFile}`)
    if (pkg.license !== 'Apache-2.0') throw new Error(`${base}: license=${pkg.license}, expected Apache-2.0`)
    if (pkg.engines?.node !== '>=22') {
      throw new Error(`${base}: engines.node must be ">=22", got ${JSON.stringify(pkg.engines)}`)
    }
    assertArraysEqual(pkg.os, spec.os, `${spec.name} os`)
    assertArraysEqual(pkg.cpu, spec.cpu, `${spec.name} cpu`)
    if (spec.libc) assertArraysEqual(pkg.libc, spec.libc, `${spec.name} libc`)
    else if (pkg.libc !== undefined) throw new Error(`${spec.name} libc must be undefined`)
  }
}

function verifyManifestAndTarballs(
  distDir,
  {
    expectedVersion = null,
    expectedManifestSha256 = null,
    expectedSourceCommit = null,
    expectLicense = false,
  } = {},
) {
  if (fs.existsSync(path.join(distDir, '.npmrc'))) {
    throw new Error(`Refusing to use ${distDir}: unexpected .npmrc found`)
  }
  const manifestPath = path.join(distDir, 'manifest.json')
  if (expectedManifestSha256 != null) {
    const actual = sha256File(manifestPath)
    if (actual !== expectedManifestSha256.toLowerCase()) {
      throw new Error(
        `manifest.json SHA-256 mismatch: expected ${expectedManifestSha256.toLowerCase()}, got ${actual}`,
      )
    }
  }
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'))
  if (manifest.schema !== 1 || !Array.isArray(manifest.packages)) {
    throw new Error('Invalid manifest.json')
  }
  if (expectedVersion != null && manifest.version !== expectedVersion) {
    throw new Error(`manifest.json version ${manifest.version} != expected ${expectedVersion}`)
  }
  if (manifest.sourceCommit != null && !COMMIT_RE.test(manifest.sourceCommit)) {
    throw new Error(`Invalid manifest.json sourceCommit: ${manifest.sourceCommit}`)
  }
  if (expectedSourceCommit != null) {
    if ((manifest.sourceCommit ?? '').toLowerCase() !== expectedSourceCommit.toLowerCase()) {
      throw new Error(
        `manifest.json sourceCommit ${manifest.sourceCommit ?? 'missing'} != expected ${expectedSourceCommit}`,
      )
    }
  }
  assertArraysEqual(
    manifest.packages.map((p) => p.name),
    EXPECTED_ORDER,
    'manifest.json package order',
  )

  for (let i = 0; i < manifest.packages.length; i += 1) {
    const entry = manifest.packages[i]
    const spec = EXPECTED_PACKAGES[i]
    if (entry.version !== manifest.version) {
      throw new Error(`manifest entry ${entry.name} version ${entry.version} != ${manifest.version}`)
    }
    if (entry.platformArchABI !== spec.platformArchABI) {
      throw new Error(`manifest entry ${entry.name} platformArchABI mismatch`)
    }
    if (
      typeof entry.filename !== 'string' ||
      entry.filename.length === 0 ||
      entry.filename.includes('/') ||
      entry.filename.includes('\\')
    ) {
      throw new Error(`Invalid filename in manifest: ${JSON.stringify(entry.filename)}`)
    }
    const tgzPath = path.join(distDir, entry.filename)
    if (path.dirname(tgzPath) !== distDir) {
      throw new Error(`Manifest filename escapes directory: ${entry.filename}`)
    }
    const bytes = fs.statSync(tgzPath).size
    if (entry.bytes !== bytes) {
      throw new Error(`Size mismatch for ${entry.filename}: manifest=${entry.bytes}, actual=${bytes}`)
    }
    const sha = sha256File(tgzPath)
    if (entry.sha256 !== sha) {
      throw new Error(`Checksum mismatch for ${entry.filename}: ${sha} != ${entry.sha256}`)
    }
    verifyTarball(tgzPath, spec, manifest.version, {
      expectLicense,
      checkMainFiles: spec.name === '@bittensor/sdk',
    })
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

function rewriteNativeLoaderVersion(loaderPath, fromVersion, toVersion) {
  if (fromVersion === toVersion) return
  const source = fs.readFileSync(loaderPath, 'utf8')
  const checkNeedle = `bindingPackageVersion !== '${fromVersion}'`
  const msgNeedle = `expected ${fromVersion} but got`
  if (!source.includes(checkNeedle)) {
    throw new Error(`native.cjs is missing expected version check ${JSON.stringify(checkNeedle)}`)
  }
  if (!source.includes(msgNeedle)) {
    throw new Error(`native.cjs is missing expected version message ${JSON.stringify(msgNeedle)}`)
  }
  fs.writeFileSync(
    loaderPath,
    source
      .replaceAll(checkNeedle, `bindingPackageVersion !== '${toVersion}'`)
      .replaceAll(msgNeedle, `expected ${toVersion} but got`),
  )
}

module.exports = {
  COMMIT_RE,
  EXPECTED_ORDER,
  EXPECTED_PACKAGES,
  EXPECTED_REPOSITORY_URL,
  EXPECTED_TARGETS,
  PLATFORM_NAMES,
  PRERELEASE_RE,
  REQUIRED_MAIN_FILES,
  SEMVER_RE,
  SHA256_RE,
  STABLE_SEMVER_RE,
  assertArraysEqual,
  assertSafeTarball,
  assertStrictPublishConfig,
  cleanOutDir,
  packDirectory,
  readTarballFile,
  rewriteNativeLoaderVersion,
  sha256File,
  verifyManifestAndTarballs,
  verifyTarball,
}
