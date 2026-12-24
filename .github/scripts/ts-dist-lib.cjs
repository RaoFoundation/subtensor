#!/usr/bin/env node
'use strict'

/**
 * TypeScript SDK npm release library: isolated npm context, safe tar helpers
 * (`ts-archive.py`), tarball packer, and manifest validator.
 *
 * SemVer 2.0.0, dist-tag, registry URL, target resolution, and
 * optionalDependencies policy are owned solely by `check-ts-release.py`;
 * `ts-targets.json` owns target metadata, `maxTarballBytes`, and `maxDistributionBytes`.
 */

const crypto = require('node:crypto')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { execFileSync, spawnSync } = require('node:child_process')

const ARCHIVE_PY = path.join(__dirname, 'ts-archive.py')
const CHECK_TS_PY = path.join(__dirname, 'check-ts-release.py')
const TARGET_CATALOG = JSON.parse(fs.readFileSync(path.join(__dirname, 'ts-targets.json'), 'utf8'))
const EXPECTED_REPOSITORY_URL = TARGET_CATALOG.repositoryUrl
const MAX_TARBALL_BYTES = TARGET_CATALOG.maxTarballBytes
const MAX_DISTRIBUTION_BYTES = TARGET_CATALOG.maxDistributionBytes
const EXPECTED_TARGETS = TARGET_CATALOG.targets
const MAX_EXEC_BUFFER = 32 * 1024 * 1024

const SHA256_RE = /^[0-9a-f]{64}$/
const COMMIT_RE = /^[0-9a-f]{40}$/
const REPO_ID_RE = /^[0-9]+$/
const SCRUB_ENV_RE = /^(npm_token|node_auth_token|npm_config_|npm_id_token|sigstore_id_token)/i
const SOURCE_MAP_COMMENT_RE = /\r?\n\/\/# sourceMappingURL=[^\r\n]*\s*$/

const REQUIRED_MAIN_FILES = [
  'package/package.json', 'package/native.cjs', 'package/native.generated.d.ts',
  'package/dist/index.js', 'package/dist/index.mjs', 'package/dist/index.d.ts',
  'package/dist/browser.mjs', 'package/dist/browser.d.ts', 'package/dist/extension-dapp.js',
  'package/dist/wasm/package.json', 'package/dist/wasm/bittensor_core_wasm.js',
  'package/dist/wasm/bittensor_core_wasm_bg.js', 'package/dist/wasm/bittensor_core_wasm_bg.wasm',
  'package/README.md', 'package/SHARED_POLICY.md',
]

// L5: honor PYTHON_BIN when set by callers such as publish-ts-npm.cjs --python-bin.
const getPythonBin = () => process.env.PYTHON_BIN || 'python3'

function runCheckHelper(args, { input } = {}) {
  const res = spawnSync(getPythonBin(), [CHECK_TS_PY, ...args], {
    encoding: 'utf8',
    maxBuffer: MAX_EXEC_BUFFER,
    ...(input !== undefined ? { input } : {}),
  })
  if (res.error) throw res.error
  return res
}

function semverPredicate(op, ...args) {
  if (args.some((a) => typeof a !== 'string')) return false
  const res = runCheckHelper(['--semver', op, ...args])
  if (res.status === 0) return true
  if (res.status === 1) return false
  throw new Error((res.stderr || res.stdout || `check-ts-release.py --semver ${op} exited ${res.status}`).trim())
}
const isStrictSemver = (v) => semverPredicate('valid', v)
const isStableSemver = (v) => semverPredicate('stable', v)
const isPrereleaseSemver = (v) => semverPredicate('prerelease', v)
const isSemverGte = (actual, minimum) => semverPredicate('gte', actual, minimum)
function compareSemver(a, b) {
  if (typeof a !== 'string' || typeof b !== 'string') {
    throw new Error(`Cannot compare non-SemVer versions: ${JSON.stringify(a)} vs ${JSON.stringify(b)}`)
  }
  const res = runCheckHelper(['--semver', 'compare', a, b])
  if (res.status !== 0) throw new Error((res.stderr || res.stdout || `compareSemver exited ${res.status}`).trim())
  return Number(res.stdout.trim())
}

function validatePublishArgs(payload) {
  const res = runCheckHelper(['--validate-publish-args'], { input: JSON.stringify(payload) })
  if (res.status !== 0) throw new Error((res.stderr || res.stdout || `validatePublishArgs exited ${res.status}`).trim())
  return JSON.parse(res.stdout)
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

function resolveTargetsInfo(pkgJsonPath = null) {
  const args = ['--resolve-targets', ...(pkgJsonPath ? ['--package-json', pkgJsonPath] : [])]
  const res = runCheckHelper(args)
  if (res.status !== 0) throw new Error((res.stderr || res.stdout || `resolveTargets failed (${res.status})`).trim())
  return JSON.parse(res.stdout)
}

function resolveTargets(pkgJsonPath = null) {
  return pkgJsonPath ? resolveTargetsInfo(pkgJsonPath).targets : EXPECTED_TARGETS
}

function assertOptionalDependencies(pkg, targets, version, label = 'package.json') {
  const payload = JSON.stringify({
    optionalDependencies: pkg?.optionalDependencies ?? null,
    platformPackages: targets.map((t) => t.name),
    version,
    label,
  })
  const res = runCheckHelper(['--validate-optional-deps'], { input: payload })
  if (res.status !== 0) throw new Error((res.stderr || res.stdout || `${label}: optionalDependencies mismatch`).trim())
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

const packageSpecsFor = (targets = EXPECTED_TARGETS) => [...targets, { name: '@bittensor/sdk', platformArchABI: null }]
const sha256File = (p) => crypto.createHash('sha256').update(fs.readFileSync(p)).digest('hex')
function assertArraysEqual(actual, expected, label) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) throw new Error(`${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`)
}

function tarballSlugForName(pkgName) {
  return pkgName.replace(/^@/, '').replace(/\//g, '-')
}

function commitStagedFiles(stageOutDir, outDir, expectedFilenames, targets = EXPECTED_TARGETS) {
  fs.mkdirSync(outDir, { recursive: true })
  const resolvedStage = fs.realpathSync(stageOutDir)
  const resolvedOut = fs.realpathSync(outDir)
  if (resolvedStage === resolvedOut) throw new Error('Stage directory must differ from output directory')
  const keepNames = new Set([...expectedFilenames, 'manifest.json'])
  // L9: remove only previously recorded manifest filenames and tarballs matching exact
  // package slugs from `packageSpecsFor` followed by a valid SemVer version suffix —
  // preserving unrelated same-prefix files such as `bittensor-sdk-utils-1.0.0.tgz`.
  const priorManifestPath = path.join(resolvedOut, 'manifest.json')
  if (fs.existsSync(priorManifestPath)) {
    try {
      const prior = JSON.parse(fs.readFileSync(priorManifestPath, 'utf8'))
      if (prior?.schema === 1 && Array.isArray(prior.packages)) {
        for (const p of prior.packages) {
          if (typeof p?.filename === 'string' && !p.filename.includes('/') && !p.filename.includes('\\') && !keepNames.has(p.filename)) {
            fs.rmSync(path.join(resolvedOut, p.filename), { force: true })
          }
        }
      }
    } catch {}
  }
  const slugPrefixes = packageSpecsFor(targets).map((s) => `${tarballSlugForName(s.name)}-`)
  for (const name of fs.readdirSync(resolvedOut)) {
    if (!name.endsWith('.tgz') || keepNames.has(name)) continue
    const stem = name.slice(0, -4)
    const matchedPrefix = slugPrefixes.find((pfx) => stem.startsWith(pfx) && isStrictSemver(stem.slice(pfx.length)))
    if (matchedPrefix) fs.rmSync(path.join(resolvedOut, name), { force: true })
  }
  for (const name of keepNames) {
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

const assertSafeTarball = (tgz) => JSON.parse(execFileSync(getPythonBin(), [ARCHIVE_PY, 'inspect-tar', tgz], { encoding: 'utf8', maxBuffer: MAX_EXEC_BUFFER }))
const readTarballFile = (tgz, member) => execFileSync(getPythonBin(), [ARCHIVE_PY, 'read-tar', tgz, member], { encoding: 'utf8', maxBuffer: MAX_EXEC_BUFFER })
const extractSafeTarball = (tgz, dest) => execFileSync(getPythonBin(), [ARCHIVE_PY, 'extract-tar', tgz, dest], { stdio: 'inherit' })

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

function escapeRe(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

function assertLoaderVersionBeforeRequire(source, targets, version, label = 'native.cjs') {
  if (source.includes('NAPI_RS_ENFORCE_VERSION_CHECK')) {
    throw new Error(`${label} must enforce version checks unconditionally`)
  }
  if (!source.includes(`bindingPackageVersion !== '${version}'`) || !source.includes(`expected ${version} but got`)) {
    throw new Error(`${label} missing version check for ${version}`)
  }
  for (const t of targets) {
    const pkg = t.name
    if (source.includes(`const binding = require('${pkg}')`)) {
      throw new Error(`${label} must check ${pkg}/package.json version before requiring ${pkg}`)
    }
    const verIdx = source.indexOf(`require('${pkg}/package.json').version`)
    const reqIdx = source.indexOf(`return require('${pkg}')`)
    if (verIdx < 0 || reqIdx < 0 || verIdx > reqIdx) {
      throw new Error(`${label} must validate ${pkg}/package.json version before requiring ${pkg}`)
    }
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
  // L15: reorder each @napi-rs/cli platform block so `package.json` version check runs
  // BEFORE `require('@bittensor/sdk-<abi>')` initializes the native addon.
  for (const t of targets) {
    const esc = escapeRe(t.name)
    const re = new RegExp(
      `const binding = require\\('${esc}'\\)\\r?\\n([ \\t]*)const bindingPackageVersion = require\\('${esc}/package\\.json'\\)\\.version\\r?\\n([\\s\\S]*?)return binding\\b`,
      'g',
    )
    source = source.replace(re, (_m, indent, checkBody) => (
      `const bindingPackageVersion = require('${t.name}/package.json').version\n${checkBody}return require('${t.name}')`
    ))
  }
  assertLoaderVersionBeforeRequire(source, targets, toVersion, 'native.cjs')
  const matches = source.split(`bindingPackageVersion !== '${toVersion}'`).length - 1
  if (matches < targets.length) throw new Error(`native.cjs has ${matches} version checks for ${toVersion}, expected >= ${targets.length}`)
  fs.writeFileSync(loaderPath, source)
}

function verifyTarball(tarballPath, spec, version, { expectLicense = false, checkMainFiles = false, targets = EXPECTED_TARGETS, maxTarballBytes = MAX_TARBALL_BYTES } = {}) {
  const base = path.basename(tarballPath)
  const size = fs.statSync(tarballPath).size
  if (size > maxTarballBytes) throw new Error(`${base}: tarball size ${size} exceeds limit (${maxTarballBytes} bytes)`)
  const entries = assertSafeTarball(tarballPath), entrySet = new Set(entries)
  const pkg = JSON.parse(readTarballFile(tarballPath, 'package/package.json'))
  if (pkg.name !== spec.name || pkg.version !== version) throw new Error(`${base}: metadata ${pkg.name}@${pkg.version} != ${spec.name}@${version}`)
  if (pkg.private) throw new Error(`${base}: package must not have private: true`)
  if ('tag' in pkg) throw new Error(`${base}: package.json must not declare top-level "tag"`)
  if (pkg.scripts !== undefined) throw new Error(`${base}: published package.json must not contain scripts`)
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
    assertLoaderVersionBeforeRequire(loader, targets, version, `${base}: package/native.cjs`)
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
  const stdout = execFileSync('npm', ['pack', '--ignore-scripts', '--json', '--pack-destination', outDir], { cwd: pkgDir, encoding: 'utf8', maxBuffer: MAX_EXEC_BUFFER })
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

function writeManifest(outDir, { version, sourceCommit = null, workflowCommit = null, packages, maxDistributionBytes = MAX_DISTRIBUTION_BYTES }) {
  const totalBytes = packages.reduce((acc, p) => acc + p.bytes, 0)
  if (totalBytes > maxDistributionBytes) {
    throw new Error(`Total TS distribution size (${totalBytes} bytes) exceeds limit (${maxDistributionBytes} bytes)`)
  }
  const manifest = { schema: 1, version, ...(sourceCommit ? { sourceCommit } : {}), ...(workflowCommit ? { workflowCommit } : {}), packages }
  fs.writeFileSync(path.join(outDir, 'manifest.json'), `${JSON.stringify(manifest, null, 2)}\n`)
  return manifest
}

function verifyManifestAndTarballs(
  distDir,
  {
    expectedVersion = null, expectedManifestSha256 = null, expectedSourceCommit = null,
    expectLicense = false, targets = EXPECTED_TARGETS, skipTarballInspect = false, onlyPackage = null,
    maxTarballBytes = MAX_TARBALL_BYTES, maxDistributionBytes = MAX_DISTRIBUTION_BYTES,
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
  if (onlyPackage != null && !specs.some((s) => s.name === onlyPackage)) {
    throw new Error(`Unknown --only-package: ${onlyPackage}`)
  }
  if (manifest.packages.some((p) => !p || typeof p !== 'object' || Array.isArray(p))) throw new Error('Invalid manifest.json package entry')
  assertArraysEqual(manifest.packages.map((p) => p.name), specs.map((s) => s.name), 'manifest.json package order')
  let totalBytes = 0
  for (let i = 0; i < manifest.packages.length; i += 1) {
    const entry = manifest.packages[i], spec = specs[i]
    if (entry.version !== manifest.version || entry.platformArchABI !== spec.platformArchABI) throw new Error(`manifest entry ${entry.name} version/ABI mismatch`)
    if (typeof entry.filename !== 'string' || !entry.filename || entry.filename.includes('/') || entry.filename.includes('\\') || entry.filename === '.' || entry.filename === '..') {
      throw new Error(`Invalid filename in manifest: ${JSON.stringify(entry.filename)}`)
    }
    if (typeof entry.bytes !== 'number' || !Number.isInteger(entry.bytes) || entry.bytes < 0 || entry.bytes > maxTarballBytes) {
      throw new Error(`Invalid bytes in manifest for ${entry.name}: ${JSON.stringify(entry.bytes)}`)
    }
    totalBytes += entry.bytes
    if (totalBytes > maxDistributionBytes) {
      throw new Error(`Total TS distribution size (${totalBytes} bytes) exceeds limit (${maxDistributionBytes} bytes)`)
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
      verifyTarball(tgzPath, spec, manifest.version, { expectLicense, checkMainFiles: spec.name === '@bittensor/sdk', targets, maxTarballBytes })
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
  if (cmd === 'targets') {
    const idx = rest.indexOf('--package-json')
    console.log(JSON.stringify(resolveTargetsInfo(idx >= 0 ? rest[idx + 1] : null)))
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
  throw new Error('Usage: ts-dist-lib.cjs <semver|sha256|inspect-package|targets|verify-manifest> ...')
}

if (require.main === module) {
  try { runCli(process.argv.slice(2)) }
  catch (err) { console.error(err instanceof Error ? err.message : err); process.exit(2) }
}

module.exports = {
  COMMIT_RE, EXPECTED_REPOSITORY_URL, EXPECTED_TARGETS, MAX_DISTRIBUTION_BYTES, MAX_TARBALL_BYTES,
  REPO_ID_RE, REQUIRED_MAIN_FILES, SHA256_RE,
  assertArraysEqual, assertLoaderVersionBeforeRequire, assertOptionalDependencies, assertSafeTarball,
  assertStrictPublishConfig, collectErrorText, commitStagedFiles, compareSemver, createIsolatedNpmContext,
  extractSafeTarball, hardenNativeLoader, inspectPackage, isPrereleaseSemver, isSemverGte, isStableSemver,
  isStrictSemver, packAndRecord, packDirectory, packageSpecsFor, readTarballFile, resolveTargets,
  resolveTargetsInfo, sha256File, stripSourceMapComments, validatePublishArgs, verifyManifestAndTarballs,
  verifyTarball, writeManifest,
}
