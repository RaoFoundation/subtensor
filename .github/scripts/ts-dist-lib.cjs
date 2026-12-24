#!/usr/bin/env node
'use strict'

/**
 * TypeScript SDK npm release library: isolated npm context, safe tar helpers
 * (`release_archive.py`), tarball packer, deterministic published `native.cjs`
 * loader template + byte-exact verification (M-8), and manifest verification
 * delegating to `release_archive.py` (M2).
 *
 * SemVer 2.0.0, dist-tag, registry URL, target resolution, and
 * optionalDependencies policy are owned solely by `check-ts-release.py`;
 * `ts-targets.json` owns target metadata, `maxTarballBytes`, and `maxDistributionBytes`.
 */

const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { execFileSync, spawnSync } = require('node:child_process')

const ARCHIVE_PY = path.join(__dirname, 'release_archive.py')
const CHECK_TS_PY = path.join(__dirname, 'check-ts-release.py')
const TARGET_CATALOG = JSON.parse(fs.readFileSync(path.join(__dirname, 'ts-targets.json'), 'utf8'))
const EXPECTED_REPOSITORY_URL = TARGET_CATALOG.repositoryUrl
const MAX_TARBALL_BYTES = TARGET_CATALOG.maxTarballBytes
const MAX_DISTRIBUTION_BYTES = TARGET_CATALOG.maxDistributionBytes
const EXPECTED_TARGETS = TARGET_CATALOG.targets
const MAX_EXEC_BUFFER = 32 * 1024 * 1024

const SHA256_RE = new RegExp(TARGET_CATALOG.patterns.sha256)
const COMMIT_RE = new RegExp(TARGET_CATALOG.patterns.commit)
const REPO_ID_RE = new RegExp(TARGET_CATALOG.patterns.repoId)
const SCRUB_ENV_RE = /^(npm_token|node_auth_token|npm_config_|npm_id_token|sigstore_id_token)/i
const SOURCE_MAP_COMMENT_RE = /\r?\n\/\/# sourceMappingURL=[^\r\n]*\s*$/

// L14: include package/dist/browser.js alongside browser.mjs and wasm-url.mjs.
const REQUIRED_MAIN_FILES = [
  'package/package.json', 'package/native.cjs', 'package/native.generated.d.ts',
  'package/dist/index.js', 'package/dist/index.mjs', 'package/dist/index.d.ts',
  'package/dist/browser.js', 'package/dist/browser.mjs', 'package/dist/browser.d.ts',
  'package/dist/wasm-url.mjs', 'package/dist/extension-dapp.js',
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

const semverCache = new Map()

function semverBatch(checks) {
  if (!Array.isArray(checks) || checks.length === 0) return []
  const missing = []
  const missingKeys = []
  // L-1: use unambiguous JSON cache keys and preserve integer results for `'compare'`.
  const keyFor = (item) => JSON.stringify(item)
  for (const item of checks) {
    if (!Array.isArray(item) || item.length < 2 || item.slice(1).some((a) => typeof a !== 'string')) {
      continue
    }
    const k = keyFor(item)
    if (!semverCache.has(k) && !missingKeys.includes(k)) {
      missingKeys.push(k)
      missing.push(item)
    }
  }
  if (missing.length > 0) {
    const res = runCheckHelper(['--semver-batch'], { input: JSON.stringify(missing) })
    if (res.status !== 0) {
      throw new Error((res.stderr || res.stdout || `check-ts-release.py --semver-batch exited ${res.status}`).trim())
    }
    const parsed = JSON.parse(res.stdout)
    if (!Array.isArray(parsed) || parsed.length !== missing.length) {
      throw new Error('Unexpected --semver-batch response length')
    }
    for (let i = 0; i < missing.length; i += 1) {
      semverCache.set(missingKeys[i], parsed[i])
    }
  }
  return checks.map((item) => {
    if (!Array.isArray(item) || item.length < 2 || item.slice(1).some((a) => typeof a !== 'string')) {
      return item?.[0] === 'compare' ? null : false
    }
    const value = semverCache.get(keyFor(item))
    return item[0] === 'compare' ? value : Boolean(value)
  })
}

function semverPredicate(op, ...args) {
  if (args.some((a) => typeof a !== 'string')) return false
  return semverBatch([[op, ...args]])[0]
}
const isStrictSemver = (v) => semverPredicate('valid', v)
const isStableSemver = (v) => semverPredicate('stable', v)
const isPrereleaseSemver = (v) => semverPredicate('prerelease', v)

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

const packageSpecsFor = (targets = EXPECTED_TARGETS) => [...targets, { name: '@bittensor/sdk', platformArchABI: null }]

// L-20: delegate streaming file hashing to shared `release_archive.py digest-file`.
function digestFile(filePath, algorithm = 'sha256') {
  const hex = execFileSync(getPythonBin(), [ARCHIVE_PY, 'digest-file', algorithm, filePath], {
    encoding: 'utf8',
    maxBuffer: MAX_EXEC_BUFFER,
  }).trim()
  return Buffer.from(hex, 'hex')
}

const sha256File = (filePath) => digestFile(filePath, 'sha256').toString('hex')

// L-8: single flat-filename validator rejecting empty, dot segments, path separators, and NUL bytes.
function isSafeFlatFilename(name) {
  return (
    typeof name === 'string' &&
    name.length > 0 &&
    name !== '.' &&
    name !== '..' &&
    !name.includes('/') &&
    !name.includes('\\') &&
    !name.includes('\0')
  )
}

function assertArraysEqual(actual, expected, label) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) throw new Error(`${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`)
}

function tarballSlugForName(pkgName) {
  return pkgName.replace(/^@/, '').replace(/\//g, '-')
}

// L1: commit staged tarballs + manifest.json via a sibling temp directory swap so a
// mid-write failure never leaves `outDir` holding a mixed/partial distribution.
function commitStagedFiles(stageOutDir, outDir, expectedFilenames, targets = EXPECTED_TARGETS) {
  fs.mkdirSync(outDir, { recursive: true })
  const resolvedStage = fs.realpathSync(stageOutDir)
  const resolvedOut = fs.realpathSync(outDir)
  if (resolvedStage === resolvedOut) throw new Error('Stage directory must differ from output directory')
  const keepNames = new Set([...expectedFilenames, 'manifest.json'])
  for (const name of keepNames) {
    if (!isSafeFlatFilename(name)) {
      throw new Error(`Invalid staged output filename: ${JSON.stringify(name)}`)
    }
    const src = path.join(resolvedStage, name)
    if (!fs.existsSync(src) || !fs.statSync(src).isFile()) {
      throw new Error(`Missing staged output file: ${name}`)
    }
  }

  // Identify stale managed tarballs in `resolvedOut` that should not survive the commit.
  const staleManaged = new Set(['manifest.json'])
  const priorManifestPath = path.join(resolvedOut, 'manifest.json')
  if (fs.existsSync(priorManifestPath)) {
    try {
      const prior = JSON.parse(fs.readFileSync(priorManifestPath, 'utf8'))
      if (prior?.schema === 1 && Array.isArray(prior.packages)) {
        for (const p of prior.packages) {
          if (isSafeFlatFilename(p?.filename)) {
            staleManaged.add(p.filename)
          }
        }
      }
    } catch {}
  }
  const slugPrefixes = packageSpecsFor(targets).map((s) => `${tarballSlugForName(s.name)}-`)
  const tgzCandidates = []
  for (const name of fs.readdirSync(resolvedOut)) {
    if (!name.endsWith('.tgz')) continue
    const stem = name.slice(0, -4)
    const pfx = slugPrefixes.find((p) => stem.startsWith(p))
    if (pfx) tgzCandidates.push({ name, version: stem.slice(pfx.length) })
  }
  if (tgzCandidates.length > 0) {
    const validFlags = semverBatch(tgzCandidates.map((c) => ['valid', c.version]))
    for (let i = 0; i < tgzCandidates.length; i += 1) {
      if (validFlags[i]) staleManaged.add(tgzCandidates[i].name)
    }
  }

  const moveOrCopy = (src, dst) => {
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

  const parentDir = path.dirname(resolvedOut)
  const swapDir = fs.mkdtempSync(path.join(parentDir, '.ts-dist-swap-'))
  const backupDir = path.join(parentDir, `.ts-dist-bak-${process.pid}-${Date.now()}`)
  try {
    // Preserve unrelated user files inside `resolvedOut` in the replacement directory.
    for (const entry of fs.readdirSync(resolvedOut, { withFileTypes: true })) {
      if (staleManaged.has(entry.name) || keepNames.has(entry.name)) continue
      fs.cpSync(path.join(resolvedOut, entry.name), path.join(swapDir, entry.name), {
        recursive: true, verbatimSymlinks: true,
      })
    }
    for (const name of keepNames) {
      moveOrCopy(path.join(resolvedStage, name), path.join(swapDir, name))
    }
    let swapped = false
    try {
      fs.renameSync(resolvedOut, backupDir)
      try {
        fs.renameSync(swapDir, resolvedOut)
        swapped = true
      } catch (err) {
        try { fs.renameSync(backupDir, resolvedOut) } catch {}
        throw err
      }
    } catch (err) {
      // M10: once the atomic swap succeeded, never enter the non-atomic fallback (which would
      // remove committed files from `resolvedOut` after `swapDir` was already moved).
      if (swapped || !err || (err.code !== 'EBUSY' && err.code !== 'EPERM' && err.code !== 'EXDEV')) throw err
      // Fallback when `outDir` cannot be renamed (e.g. mountpoint or cwd): move tarballs
      // first and move `manifest.json` last after verifying every tarball landed cleanly.
      for (const name of staleManaged) {
        if (!keepNames.has(name)) fs.rmSync(path.join(resolvedOut, name), { force: true })
      }
      for (const name of expectedFilenames) {
        fs.rmSync(path.join(resolvedOut, name), { force: true })
        moveOrCopy(path.join(swapDir, name), path.join(resolvedOut, name))
      }
      fs.rmSync(path.join(resolvedOut, 'manifest.json'), { force: true })
      moveOrCopy(path.join(swapDir, 'manifest.json'), path.join(resolvedOut, 'manifest.json'))
    }
    // M10: remove the replaced backup outside the rename-fallback try/catch so a post-swap
    // EBUSY/EPERM on `backupDir` can never touch or corrupt the newly committed `resolvedOut`.
    if (swapped) {
      try { fs.rmSync(backupDir, { recursive: true, force: true }) } catch {}
    }
  } finally {
    try { fs.rmSync(swapDir, { recursive: true, force: true }) } catch {}
  }
}

// M-1: strictly validate registry origin URL before writing into `user.npmrc` (rejects
// newlines/whitespace/control chars, userinfo, paths, queries, fragments, invalid ports,
// and non-HTTPS origins outside loopback).
const LOCAL_REGISTRY_HOSTS = new Set(['127.0.0.1', 'localhost', '[::1]', '::1'])
function validateRegistryUrl(registry) {
  if (typeof registry !== 'string' || registry.length === 0 || /[\s\x00-\x1f\x7f]/.test(registry)) {
    throw new Error(`Invalid npm registry URL: ${JSON.stringify(registry)}`)
  }
  let parsed
  try {
    parsed = new URL(registry)
  } catch {
    throw new Error(`Invalid npm registry URL: ${JSON.stringify(registry)}`)
  }
  if (parsed.username || parsed.password || parsed.search || parsed.hash) {
    throw new Error(`Registry URL must not include credentials, query, or fragment: ${JSON.stringify(registry)}`)
  }
  if (parsed.pathname !== '' && parsed.pathname !== '/') {
    throw new Error(`Registry URL must be an origin without a path: ${JSON.stringify(registry)}`)
  }
  const host = parsed.hostname.toLowerCase()
  if (parsed.protocol !== 'https:' && !(parsed.protocol === 'http:' && LOCAL_REGISTRY_HOSTS.has(host))) {
    throw new Error(`Registry URL must use HTTPS (or loopback HTTP): ${JSON.stringify(registry)}`)
  }
  return parsed.origin
}

function createIsolatedNpmContext(registry, { prefix = 'bittensor-ts-npm-' } = {}) {
  const normReg = registry != null ? validateRegistryUrl(registry) : ''
  const root = fs.mkdtempSync(path.join(os.tmpdir(), prefix))
  const workDir = path.join(root, 'cwd')
  fs.mkdirSync(workDir, { recursive: true })
  const userConfig = path.join(root, 'user.npmrc'), globalConfig = path.join(root, 'global.npmrc')
  fs.writeFileSync(userConfig, normReg ? `registry=${normReg}/\n@bittensor:registry=${normReg}/\n` : '', { mode: 0o600 })
  fs.writeFileSync(globalConfig, '', { mode: 0o600 })
  const env = { ...process.env }
  for (const key of Object.keys(env)) if (SCRUB_ENV_RE.test(key)) delete env[key]
  if (normReg) env.NPM_CONFIG_REGISTRY = normReg
  env.NPM_CONFIG_USERCONFIG = userConfig
  env.NPM_CONFIG_GLOBALCONFIG = globalConfig
  return { root, workDir, userConfig, globalConfig, env, cleanup: () => fs.rmSync(root, { recursive: true, force: true }) }
}

const inspectNpmTarball = (tgz, { checkMainFiles = false } = {}) => JSON.parse(execFileSync(getPythonBin(), [ARCHIVE_PY, 'inspect-npm-tar', tgz, ...(checkMainFiles ? ['--check-main-files'] : [])], { encoding: 'utf8', maxBuffer: MAX_EXEC_BUFFER }))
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

// M-8: replace fragile hand-rolled JS lexing/regex rewriting with a controlled,
// deterministic published `native.cjs` template + byte-exact verification.
// Every platform branch unconditionally validates `require('<pkg>/package.json').version`
// against the exact expected version BEFORE `require('<pkg>')` can execute or initialize
// any native addon, with zero env bypasses and zero local `.node` fallback in published tarballs.
const SAFE_EXPORT_IDENT_RE = /^[A-Za-z_$][A-Za-z0-9_$]*$/
const RESERVED_EXPORT_NAMES = new Set(['__proto__', 'constructor', 'prototype'])
const REQUIRED_NATIVE_EXPORTS = ['bindingVersion']
const EXPORT_LINE_RE = /^module\.exports\.([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*(?:nativeBinding\.)?\1\s*;?$/

function extractNativeExportNames(source) {
  const names = new Set()
  for (const rawLine of String(source ?? '').split(/\r?\n/)) {
    const match = EXPORT_LINE_RE.exec(rawLine.trim())
    if (!match) continue
    const ident = match[1]
    if (SAFE_EXPORT_IDENT_RE.test(ident) && !RESERVED_EXPORT_NAMES.has(ident)) {
      names.add(ident)
    }
  }
  return [...names].sort()
}

function renderPublishedNativeLoader(version, targets = EXPECTED_TARGETS, exportNames = []) {
  if (typeof version !== 'string' || version.length === 0) {
    throw new Error(`Invalid native loader version: ${JSON.stringify(version)}`)
  }
  if (!Array.isArray(targets) || targets.length === 0) {
    throw new Error('renderPublishedNativeLoader requires a non-empty target list')
  }
  const cleanExports = [...new Set(Array.isArray(exportNames) ? exportNames : [])].sort()
  // M-5: require non-empty named exports including core native entrypoints so named ESM
  // imports from `@bittensor/sdk/native` never silently break.
  if (cleanExports.length === 0) {
    throw new Error('renderPublishedNativeLoader requires at least one named native export')
  }
  for (const req of REQUIRED_NATIVE_EXPORTS) {
    if (!cleanExports.includes(req)) {
      throw new Error(`renderPublishedNativeLoader missing required native export ${JSON.stringify(req)}`)
    }
  }
  for (const ident of cleanExports) {
    if (typeof ident !== 'string' || !SAFE_EXPORT_IDENT_RE.test(ident) || RESERVED_EXPORT_NAMES.has(ident)) {
      throw new Error(`Unsafe native export identifier: ${JSON.stringify(ident)}`)
    }
  }
  const hasLinuxGlibc = targets.some((t) => t.os?.[0] === 'linux' && t.libc?.[0] === 'glibc')
  const branches = targets.map((t) => {
    const osName = t.os?.[0]
    const cpuName = t.cpu?.[0]
    const libcName = t.libc?.[0] ?? null
    if (!osName || !cpuName || typeof t.name !== 'string' || !t.name) {
      throw new Error(`Invalid target metadata for native loader: ${JSON.stringify(t)}`)
    }
    const pkgLit = JSON.stringify(t.name)
    const metaLit = JSON.stringify(`${t.name}/package.json`)
    if (osName === 'linux' && libcName === 'glibc') {
      return [
        `  if (platform === ${JSON.stringify(osName)} && arch === ${JSON.stringify(cpuName)}) {`,
        '    if (isMusl()) {',
        `      throw new Error(\`Unsupported platform: \${platform}-\${arch} (musl). @bittensor/sdk native addons require glibc on Linux.\`)`,
        '    }',
        `    return requireChecked(${pkgLit}, () => require(${metaLit}), () => require(${pkgLit}))`,
        '  }',
      ].join('\n')
    }
    return [
      `  if (platform === ${JSON.stringify(osName)} && arch === ${JSON.stringify(cpuName)}) {`,
      `    return requireChecked(${pkgLit}, () => require(${metaLit}), () => require(${pkgLit}))`,
      '  }',
    ].join('\n')
  })

  const lines = [
    "'use strict'",
    '// Generated deterministically for published @bittensor/sdk npm tarballs (M-8).',
    '// Always validates the matching platform package version BEFORE loading any native addon.',
    `const EXPECTED_VERSION = ${JSON.stringify(version)}`,
    '',
    ...(hasLinuxGlibc
      ? [
          '// L-21: use standard `detect-libc` (with minimal `process.report` fallback if omitted in stubbed installs).',
          'function isMusl() {',
          "  if (process.platform !== 'linux') return false",
          '  try {',
          "    const { familySync, MUSL } = require('detect-libc')",
          '    return familySync() === MUSL',
          '  } catch (err) {',
          "    if (err && err.code !== 'MODULE_NOT_FOUND') throw err",
          '  }',
          '  try {',
          '    const raw = process.report?.getReport?.()',
          "    const report = typeof raw === 'string' ? JSON.parse(raw) : raw",
          "    if (typeof report?.header?.glibcVersionRuntime === 'string' && report.header.glibcVersionRuntime.length > 0) return false",
          "    return Array.isArray(report?.sharedObjects) && report.sharedObjects.some((s) => typeof s === 'string' && s.includes('musl'))",
          '  } catch {',
          '    return false',
          '  }',
          '}',
          '',
        ]
      : []),
    'function requireChecked(pkgName, loadMeta, loadAddon) {',
    '  const bindingPackageVersion = loadMeta().version',
    '  if (bindingPackageVersion !== EXPECTED_VERSION) {',
    '    throw new Error(',
    '      `Native binding package version mismatch for ${pkgName}, expected ${EXPECTED_VERSION} but got ${bindingPackageVersion}. You can reinstall dependencies to fix this issue.`,',
    '    )',
    '  }',
    '  return loadAddon()',
    '}',
    '',
    'function requireNative() {',
    '  const { platform, arch } = process',
    ...branches,
    '  throw new Error(`Unsupported platform: ${platform}-${arch}. Supported platforms: ${SUPPORTED_PLATFORMS.join(\', \')}.`)',
    '}',
    '',
    `const SUPPORTED_PLATFORMS = ${JSON.stringify(targets.map((t) => t.platformArchABI || t.name))}`,
    'const nativeBinding = requireNative()',
    'module.exports = nativeBinding',
    ...cleanExports.map((ident) => `module.exports.${ident} = nativeBinding.${ident}`),
    '',
  ]
  return lines.join('\n')
}

function assertLoaderVersionBeforeRequire(source, targets, version, label = 'native.cjs') {
  if (typeof source !== 'string' || source.length === 0) {
    throw new Error(`${label} is empty`)
  }
  const exportNames = extractNativeExportNames(source)
  if (exportNames.length === 0 || !REQUIRED_NATIVE_EXPORTS.every((req) => exportNames.includes(req))) {
    throw new Error(
      `${label} does not match the deterministic published native loader template for ${version} (missing required named exports)`,
    )
  }
  const expected = renderPublishedNativeLoader(version, targets, exportNames)
  if (source !== expected) {
    throw new Error(`${label} does not match the deterministic published native loader template for ${version}`)
  }
}

function hardenNativeLoader(loaderPath, fromVersion, toVersion, targets = EXPECTED_TARGETS) {
  const source = fs.readFileSync(loaderPath, 'utf8')
  const exportNames = extractNativeExportNames(source)
  // M-5: ALWAYS validate `fromVersion` checks AND required named exports even when fromVersion === toVersion.
  const renderedFrom = renderPublishedNativeLoader(fromVersion, targets, exportNames)
  const hasNapiFromCheck =
    new RegExp(`bindingPackageVersion\\s*!==\\s*(['"])${escapeRe(fromVersion)}\\1`).test(source)
    && new RegExp(`expected\\s+${escapeRe(fromVersion)}\\s+but\\s+got`).test(source)
  if (source !== renderedFrom && !hasNapiFromCheck) {
    throw new Error(`native.cjs is missing expected version checks for ${fromVersion}`)
  }
  const rendered = renderPublishedNativeLoader(toVersion, targets, exportNames)
  assertLoaderVersionBeforeRequire(rendered, targets, toVersion, 'native.cjs')
  fs.writeFileSync(loaderPath, rendered)
}

function verifyTarball(
  tarballPath, spec, version,
  { expectLicense = false, checkMainFiles = false, expectedSourceCommit = null, targets = EXPECTED_TARGETS, maxTarballBytes = MAX_TARBALL_BYTES } = {},
) {
  const base = path.basename(tarballPath)
  const size = fs.statSync(tarballPath).size
  if (size > maxTarballBytes) throw new Error(`${base}: tarball size ${size} exceeds limit (${maxTarballBytes} bytes)`)
  const isMain = spec.name === '@bittensor/sdk'
  const inspected = inspectNpmTarball(tarballPath, { checkMainFiles: isMain })
  const entries = inspected.entries, entrySet = new Set(entries)
  if (inspected.packageJson == null) throw new Error(`${base}: missing package/package.json`)
  const pkg = JSON.parse(inspected.packageJson)
  if (pkg.name !== spec.name || pkg.version !== version) throw new Error(`${base}: metadata ${pkg.name}@${pkg.version} != ${spec.name}@${version}`)
  if (pkg.private) throw new Error(`${base}: package must not have private: true`)
  if ('tag' in pkg) throw new Error(`${base}: package.json must not declare top-level "tag"`)
  if (pkg.scripts !== undefined) throw new Error(`${base}: published package.json must not contain scripts`)
  assertStrictPublishConfig(pkg, base)
  if (pkg.repository?.url !== EXPECTED_REPOSITORY_URL) throw new Error(`${base}: unexpected repository.url ${JSON.stringify(pkg.repository)}`)
  // M8: verify embedded source-commit metadata matches manifest.json sourceCommit when present.
  if (expectedSourceCommit != null) {
    if (pkg.bittensorSourceCommit !== expectedSourceCommit) {
      throw new Error(`${base}: package.json bittensorSourceCommit ${JSON.stringify(pkg.bittensorSourceCommit)} != expected ${expectedSourceCommit}`)
    }
  } else if (pkg.bittensorSourceCommit !== undefined && !COMMIT_RE.test(String(pkg.bittensorSourceCommit))) {
    throw new Error(`${base}: invalid package.json bittensorSourceCommit ${JSON.stringify(pkg.bittensorSourceCommit)}`)
  }
  if (expectLicense && !entrySet.has('package/LICENSE')) throw new Error(`${base}: missing package/LICENSE`)

  if (isMain) {
    if (checkMainFiles) {
      for (const req of REQUIRED_MAIN_FILES) if (!entrySet.has(req)) throw new Error(`${base}: missing required entry ${req}`)
      if (inspected.wasmPackageJson == null || JSON.stringify(JSON.parse(inspected.wasmPackageJson)) !== '{"type":"module"}') {
        throw new Error(`${base}: dist/wasm/package.json must be {"type":"module"}`)
      }
      if (Array.isArray(inspected.danglingSourceMaps) && inspected.danglingSourceMaps.length > 0) {
        throw new Error(`${base}: dist files must not contain dangling sourceMappingURL comments: ${inspected.danglingSourceMaps.join(', ')}`)
      }
    }
    const stray = entries.filter((e) => e.endsWith('.node') || e.endsWith('.map'))
    if (stray.length > 0) throw new Error(`${base}: must not bundle .node/.map files: ${stray.join(', ')}`)
    assertOptionalDependencies(pkg, targets, version, base)
    if (inspected.nativeCjs == null) throw new Error(`${base}: missing package/native.cjs`)
    assertLoaderVersionBeforeRequire(inspected.nativeCjs, targets, version, `${base}: package/native.cjs`)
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

// L24: reuse createIsolatedNpmContext() for packing so npm pack runs with scrubbed env & empty npmrc.
function packDirectory(pkgDir, outDir) {
  const npmCtx = createIsolatedNpmContext(null, { prefix: 'bittensor-ts-pack-' })
  try {
    const stdout = execFileSync('npm', ['pack', '--ignore-scripts', '--json', '--pack-destination', outDir], { cwd: pkgDir, env: npmCtx.env, encoding: 'utf8', maxBuffer: MAX_EXEC_BUFFER })
    const parsed = JSON.parse(stdout)
    if (!Array.isArray(parsed) || parsed.length !== 1 || typeof parsed[0]?.filename !== 'string') {
      throw new Error(`Unexpected npm pack --json output from ${pkgDir}: ${stdout}`)
    }
    return path.join(outDir, parsed[0].filename)
  } finally {
    npmCtx.cleanup()
  }
}

function packAndRecord(pkgDir, outDir, spec, version, opts = {}) {
  const tgz = packDirectory(pkgDir, outDir)
  verifyTarball(tgz, spec, version, { checkMainFiles: spec.name === '@bittensor/sdk', ...opts })
  return { name: spec.name, version, platformArchABI: spec.platformArchABI, filename: path.basename(tgz), sha256: sha256File(tgz), bytes: fs.statSync(tgz).size }
}

function writeManifest(outDir, { version, sourceCommit = null, workflowCommit = null, packages, maxDistributionBytes = MAX_DISTRIBUTION_BYTES }) {
  const seenNames = new Set()
  const seenFiles = new Set()
  for (const p of packages) {
    if (!isSafeFlatFilename(p?.filename)) {
      throw new Error(`Invalid manifest package filename: ${JSON.stringify(p?.filename)}`)
    }
    if (seenNames.has(p.name)) {
      throw new Error(`Duplicate package name in manifest: ${p.name}`)
    }
    if (seenFiles.has(p.filename)) {
      throw new Error(`Duplicate package filename in manifest: ${p.filename}`)
    }
    seenNames.add(p.name)
    seenFiles.add(p.filename)
  }
  const totalBytes = packages.reduce((acc, p) => acc + p.bytes, 0)
  if (totalBytes > maxDistributionBytes) {
    throw new Error(`Total TS distribution size (${totalBytes} bytes) exceeds limit (${maxDistributionBytes} bytes)`)
  }
  const manifest = { schema: 1, version, ...(sourceCommit ? { sourceCommit } : {}), ...(workflowCommit ? { workflowCommit } : {}), packages }
  fs.writeFileSync(path.join(outDir, 'manifest.json'), `${JSON.stringify(manifest, null, 2)}\n`)
  return manifest
}

// M2: delegate manifest + tarball digest verification to `release_archive.py verify-manifest`
// so Python and Node share ONE authoritative validator with zero behavioral drift.
function verifyManifestAndTarballs(
  distDir,
  {
    expectedVersion = null, expectedManifestSha256 = null, expectedSourceCommit = null,
    expectLicense = false, packageJson = null, targets = null, skipTarballInspect = false, onlyPackage = null,
    maxTarballBytes = MAX_TARBALL_BYTES, maxDistributionBytes = MAX_DISTRIBUTION_BYTES,
  } = {},
) {
  if (skipTarballInspect && expectedManifestSha256 == null) {
    throw new Error('skipTarballInspect requires expectedManifestSha256')
  }
  const resolvedDist = path.resolve(distDir)
  const payload = JSON.stringify({
    distDir: resolvedDist,
    expectedVersion,
    expectedManifestSha256,
    expectedSourceCommit,
    packageJson: packageJson ? path.resolve(packageJson) : null,
    onlyPackage,
    maxTarballBytes,
    maxDistributionBytes,
  })
  const res = spawnSync(getPythonBin(), [ARCHIVE_PY, 'verify-manifest', '-'], {
    input: payload,
    encoding: 'utf8',
    maxBuffer: MAX_EXEC_BUFFER,
  })
  if (res.error) throw res.error
  if (res.status !== 0) {
    throw new Error((res.stderr || res.stdout || `release_archive.py verify-manifest exited ${res.status}`).trim())
  }
  const manifest = JSON.parse(res.stdout)
  if (!skipTarballInspect) {
    const resolvedTargets = targets ?? resolveTargets(packageJson)
    const specs = packageSpecsFor(resolvedTargets)
    const srcCommit = expectedSourceCommit ?? manifest.sourceCommit ?? null
    for (let i = 0; i < manifest.packages.length; i += 1) {
      const entry = manifest.packages[i], spec = specs[i]
      if (onlyPackage != null && entry.name !== onlyPackage) continue
      verifyTarball(path.join(resolvedDist, entry.filename), spec, manifest.version, {
        expectLicense,
        checkMainFiles: spec.name === '@bittensor/sdk',
        expectedSourceCommit: srcCommit,
        targets: resolvedTargets,
        maxTarballBytes,
      })
    }
  }
  return manifest
}

function runCli(argv) {
  const [cmd, ...rest] = argv
  if (cmd === 'targets') {
    // L17: strictly parse targets flags instead of silently ignoring unknown arguments.
    const { values } = require('node:util').parseArgs({
      args: rest, strict: true, allowPositionals: false,
      options: { 'package-json': { type: 'string' } },
    })
    console.log(JSON.stringify(resolveTargetsInfo(values['package-json'] ?? null)))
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
    if (!values['dist-dir']) throw new Error('Usage: ts-dist-lib.cjs verify-manifest --dist-dir DIR [...]')
    console.log(JSON.stringify(verifyManifestAndTarballs(values['dist-dir'], {
      expectedVersion: values['expected-version'] ?? null, expectedSourceCommit: values['expected-source-commit'] ?? null,
      expectedManifestSha256: values['expected-manifest-sha256'] ?? null, expectLicense: values['expect-license'],
      packageJson: values['package-json'] ?? null, skipTarballInspect: values['skip-tarball-inspect'],
      onlyPackage: values['only-package'] ?? null,
    })))
    return
  }
  throw new Error('Usage: ts-dist-lib.cjs <targets|verify-manifest> ...')
}

if (require.main === module) {
  try { runCli(process.argv.slice(2)) }
  catch (err) { console.error(err instanceof Error ? err.message : err); process.exit(2) }
}

module.exports = {
  COMMIT_RE, EXPECTED_REPOSITORY_URL, EXPECTED_TARGETS, MAX_DISTRIBUTION_BYTES, MAX_TARBALL_BYTES,
  REPO_ID_RE, REQUIRED_MAIN_FILES, REQUIRED_NATIVE_EXPORTS, SHA256_RE,
  assertArraysEqual, assertLoaderVersionBeforeRequire, assertOptionalDependencies,
  assertStrictPublishConfig, collectErrorText, commitStagedFiles, createIsolatedNpmContext,
  digestFile, extractNativeExportNames, extractSafeTarball, hardenNativeLoader, inspectNpmTarball,
  isPrereleaseSemver, isSafeFlatFilename, isStableSemver, isStrictSemver, packAndRecord, packDirectory,
  packageSpecsFor, readTarballFile, renderPublishedNativeLoader, resolveTargets, resolveTargetsInfo,
  semverBatch, sha256File, stripSourceMapComments, validatePublishArgs, validateRegistryUrl,
  verifyManifestAndTarballs, verifyTarball, writeManifest,
}
