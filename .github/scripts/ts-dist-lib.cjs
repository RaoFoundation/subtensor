#!/usr/bin/env node
'use strict'

/**
 * TypeScript SDK npm release library: isolated npm context, safe tar helpers
 * (`release_archive.py`), tarball packer, AST-backed native loader hardening,
 * and manifest verification delegating to `release_archive.py` (M2).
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

function tryLoadTypeScript() {
  for (const cand of [
    path.resolve(__dirname, '../../sdk/bittensor-ts/node_modules/typescript'),
    path.resolve(process.cwd(), 'sdk/bittensor-ts/node_modules/typescript'),
    'typescript',
  ]) {
    try { return require(cand) } catch {}
  }
  return null
}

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

// L2 + L24: streaming 64 KiB chunked file digest so large tarballs are never loaded wholly into memory.
function digestFile(filePath, algorithm = 'sha256') {
  const hash = crypto.createHash(algorithm)
  const buf = Buffer.allocUnsafe(65536)
  const fd = fs.openSync(filePath, 'r')
  try {
    let n = 0
    while ((n = fs.readSync(fd, buf, 0, buf.length, null)) > 0) {
      hash.update(n === buf.length ? buf : buf.subarray(0, n))
    }
  } finally {
    fs.closeSync(fd)
  }
  return hash.digest()
}

const sha256File = (filePath) => digestFile(filePath, 'sha256').toString('hex')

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
    if (!name || name.includes('/') || name.includes('\\') || name === '.' || name === '..') {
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
          if (typeof p?.filename === 'string' && !p.filename.includes('/') && !p.filename.includes('\\')) {
            staleManaged.add(p.filename)
          }
        }
      }
    } catch {}
  }
  const slugPrefixes = packageSpecsFor(targets).map((s) => `${tarballSlugForName(s.name)}-`)
  for (const name of fs.readdirSync(resolvedOut)) {
    if (!name.endsWith('.tgz')) continue
    const stem = name.slice(0, -4)
    if (slugPrefixes.some((pfx) => stem.startsWith(pfx) && isStrictSemver(stem.slice(pfx.length)))) {
      staleManaged.add(name)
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
      } finally {
        if (swapped) fs.rmSync(backupDir, { recursive: true, force: true })
      }
    } catch (err) {
      if (!err || (err.code !== 'EBUSY' && err.code !== 'EPERM' && err.code !== 'EXDEV')) throw err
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
  } finally {
    fs.rmSync(swapDir, { recursive: true, force: true })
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

// M6 + M15: strip JS line/block comments while preserving string/template literals AND
// JS regex literals so the production no-TypeScript fallback never misparses `/` inside regexes.
const REGEX_PRECEDING_KEYWORDS = new Set(['return', 'case', 'throw', 'typeof', 'void', 'delete', 'in', 'of', 'new', 'yield', 'await'])
function stripJsComments(source) {
  let out = '', i = 0
  let canStartRegex = true
  while (i < source.length) {
    const ch = source[i], next = source[i + 1]
    if (ch === "'" || ch === '"' || ch === '`') {
      const q = ch
      out += ch; i += 1
      while (i < source.length) {
        const c = source[i]
        out += c; i += 1
        if (c === '\\' && i < source.length) { out += source[i]; i += 1; continue }
        if (c === q) break
      }
      canStartRegex = false
      continue
    }
    if (ch === '/' && next === '/') {
      i += 2
      while (i < source.length && source[i] !== '\n') i += 1
      continue
    }
    if (ch === '/' && next === '*') {
      i += 2
      while (i < source.length && !(source[i] === '*' && source[i + 1] === '/')) i += 1
      i += 2
      out += ' '
      continue
    }
    if (ch === '/' && canStartRegex) {
      // Regex literal: preserve characters (including `//` or `/*` inside regex or `[...]`).
      out += ch; i += 1
      let inClass = false
      while (i < source.length) {
        const c = source[i]
        out += c; i += 1
        if (c === '\\' && i < source.length) { out += source[i]; i += 1; continue }
        if (c === '[') { inClass = true; continue }
        if (c === ']') { inClass = false; continue }
        if (c === '/' && !inClass) break
        if (c === '\n') break
      }
      while (i < source.length && /[a-z]/i.test(source[i])) { out += source[i]; i += 1 }
      canStartRegex = false
      continue
    }
    if (/[A-Za-z_$]/.test(ch)) {
      let word = ''
      while (i < source.length && /[A-Za-z0-9_$]/.test(source[i])) { word += source[i]; i += 1 }
      out += word
      canStartRegex = REGEX_PRECEDING_KEYWORDS.has(word)
      continue
    }
    if (/[0-9]/.test(ch)) {
      while (i < source.length && /[0-9.a-fA-FxXoObB_n]/.test(source[i])) { out += source[i]; i += 1 }
      canStartRegex = false
      continue
    }
    out += ch; i += 1
    if (!/\s/.test(ch)) {
      canStartRegex = '([,;:!?&|=+-*%^~<>{}'.includes(ch)
    }
  }
  return out
}

// M6 + M15 + L11: unified per-target loader invariant validator across both TypeScript AST
// mode and the regex-aware comment-stripped fallback. Prevents cross-target bypasses by
// requiring EVERY require(pkg) to be preceded by its own require(pkg/package.json) AND a
// `bindingPackageVersion !== version` check strictly between them with no intervening target require.
function assertLoaderVersionBeforeRequire(source, targets, version, label = 'native.cjs', { useAst = true } = {}) {
  const reqPositions = new Map()
  const verCheckPositions = []
  let sawEnvGuard = false
  const ts = useAst ? tryLoadTypeScript() : null
  if (ts) {
    const sf = ts.createSourceFile(label, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS)
    const visit = (node) => {
      if (ts.isIdentifier(node) && node.text === 'NAPI_RS_ENFORCE_VERSION_CHECK') sawEnvGuard = true
      if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && node.expression.text === 'require' && node.arguments.length === 1 && ts.isStringLiteral(node.arguments[0])) {
        const spec = node.arguments[0].text
        if (!reqPositions.has(spec)) reqPositions.set(spec, [])
        reqPositions.get(spec).push(node.getStart(sf))
      }
      if (
        ts.isBinaryExpression(node)
        && node.operatorToken.kind === ts.SyntaxKind.ExclamationEqualsEqualsToken
        && ts.isIdentifier(node.left) && node.left.text === 'bindingPackageVersion'
        && ts.isStringLiteral(node.right) && node.right.text === version
      ) {
        verCheckPositions.push(node.getStart(sf))
      }
      ts.forEachChild(node, visit)
    }
    visit(sf)
  } else {
    const clean = stripJsComments(source)
    sawEnvGuard = /\bNAPI_RS_ENFORCE_VERSION_CHECK\b/.test(clean)
    const verCheckRe = new RegExp(`\\bbindingPackageVersion\\s*!==\\s*(['"])${escapeRe(version)}\\1`, 'g')
    let m
    while ((m = verCheckRe.exec(clean)) !== null) verCheckPositions.push(m.index)
    const reqRe = /\brequire\(\s*(['"])([^'"]+)\1\s*\)/g
    while ((m = reqRe.exec(clean)) !== null) {
      const spec = m[2]
      if (!reqPositions.has(spec)) reqPositions.set(spec, [])
      reqPositions.get(spec).push(m.index)
    }
  }

  if (sawEnvGuard) throw new Error(`${label} must enforce version checks unconditionally`)
  if (verCheckPositions.length < targets.length) {
    throw new Error(`${label} missing version checks for ${version} (found ${verCheckPositions.length}, expected >= ${targets.length})`)
  }
  const allTargetReqEvents = []
  for (const t of targets) {
    for (const p of reqPositions.get(t.name) ?? []) allTargetReqEvents.push({ pos: p, target: t.name })
    for (const p of reqPositions.get(`${t.name}/package.json`) ?? []) allTargetReqEvents.push({ pos: p, target: t.name })
  }
  for (const t of targets) {
    const pkgReqs = reqPositions.get(t.name) ?? []
    const verReqs = reqPositions.get(`${t.name}/package.json`) ?? []
    if (pkgReqs.length === 0 || verReqs.length === 0) {
      throw new Error(`${label} missing require('${t.name}') or require('${t.name}/package.json')`)
    }
    for (const pos of pkgReqs) {
      // M15: require a dedicated `require(t.name/package.json)` -> `bindingPackageVersion !== version`
      // -> `require(t.name)` sequence for THIS target with no intervening other-target require.
      const hasDedicatedGuard = verReqs.some((vp) => (
        vp < pos
        && !allTargetReqEvents.some((ev) => ev.target !== t.name && ev.pos > vp && ev.pos < pos)
        && verCheckPositions.some((cp) => vp < cp && cp < pos)
      ))
      if (!hasDedicatedGuard) {
        throw new Error(`${label} must validate ${t.name}/package.json version before requiring ${t.name}`)
      }
    }
  }
}

function hardenNativeLoader(loaderPath, fromVersion, toVersion, targets = EXPECTED_TARGETS) {
  let source = fs.readFileSync(loaderPath, 'utf8')
  // Strip NAPI_RS_ENFORCE_VERSION_CHECK env gate regardless of whitespace/quote style.
  source = source.replace(
    /\s*&&\s*process\.env\.NAPI_RS_ENFORCE_VERSION_CHECK\s*&&\s*process\.env\.NAPI_RS_ENFORCE_VERSION_CHECK\s*!==\s*['"]0['"]/g,
    '',
  )
  if (fromVersion !== toVersion) {
    const checkRe = new RegExp(`bindingPackageVersion\\s*!==\\s*(['"])${escapeRe(fromVersion)}\\1`, 'g')
    const msgRe = new RegExp(`expected\\s+${escapeRe(fromVersion)}\\s+but\\s+got`, 'g')
    if (!checkRe.test(source) || !msgRe.test(source)) {
      throw new Error(`native.cjs is missing expected version checks for ${fromVersion}`)
    }
    source = source
      .replace(new RegExp(`bindingPackageVersion\\s*!==\\s*(['"])${escapeRe(fromVersion)}\\1`, 'g'), `bindingPackageVersion !== '${toVersion}'`)
      .replace(new RegExp(`expected\\s+${escapeRe(fromVersion)}\\s+but\\s+got`, 'g'), `expected ${toVersion} but got`)
  }
  // L11 + L15: reorder each @napi-rs/cli platform block so `package.json` version check runs
  // BEFORE `require('@bittensor/sdk-<abi>')` initializes the native addon.
  for (const t of targets) {
    const esc = escapeRe(t.name)
    const re = new RegExp(
      `const\\s+binding\\s*=\\s*require\\((['"])${esc}\\1\\)\\s*;?\\r?\\n([ \\t]*)const\\s+bindingPackageVersion\\s*=\\s*require\\((['"])${esc}/package\\.json\\3\\)\\.version\\s*;?\\r?\\n([\\s\\S]*?)return\\s+binding\\b`,
      'g',
    )
    source = source.replace(re, (_m, _q1, _indent, _q2, checkBody) => (
      `const bindingPackageVersion = require('${t.name}/package.json').version\n${checkBody}return require('${t.name}')`
    ))
  }
  assertLoaderVersionBeforeRequire(source, targets, toVersion, 'native.cjs')
  fs.writeFileSync(loaderPath, source)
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
  if (cmd === 'sha256') {
    if (rest.length !== 1 || !rest[0]) throw new Error('Usage: ts-dist-lib.cjs sha256 <file>')
    console.log(sha256File(rest[0]))
    return
  }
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
  throw new Error('Usage: ts-dist-lib.cjs <sha256|targets|verify-manifest> ...')
}

if (require.main === module) {
  try { runCli(process.argv.slice(2)) }
  catch (err) { console.error(err instanceof Error ? err.message : err); process.exit(2) }
}

module.exports = {
  COMMIT_RE, EXPECTED_REPOSITORY_URL, EXPECTED_TARGETS, MAX_DISTRIBUTION_BYTES, MAX_TARBALL_BYTES,
  REPO_ID_RE, REQUIRED_MAIN_FILES, SHA256_RE,
  assertArraysEqual, assertLoaderVersionBeforeRequire, assertOptionalDependencies,
  assertStrictPublishConfig, collectErrorText, commitStagedFiles, createIsolatedNpmContext,
  digestFile, extractSafeTarball, hardenNativeLoader, inspectNpmTarball, isPrereleaseSemver, isStableSemver,
  isStrictSemver, packAndRecord, packDirectory, packageSpecsFor, readTarballFile, resolveTargets,
  resolveTargetsInfo, sha256File, stripSourceMapComments, validatePublishArgs, verifyManifestAndTarballs,
  verifyTarball, writeManifest,
}
