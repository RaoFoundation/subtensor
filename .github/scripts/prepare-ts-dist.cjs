#!/usr/bin/env node
'use strict'

/**
 * Stage and pack `@bittensor/sdk` and its platform native addon packages into
 * verified npm tarballs plus a `manifest.json` using real `@napi-rs/cli`.
 */

const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { execFileSync } = require('node:child_process')
const { parseArgs } = require('node:util')
const {
  COMMIT_RE,
  REQUIRED_MAIN_FILES,
  assertStrictPublishConfig,
  commitStagedFiles,
  hardenNativeLoader,
  packAndRecord,
  resolveTargets,
  semverBatch,
  stripSourceMapComments,
  writeManifest,
} = require('./ts-dist-lib.cjs')

function requireNonEmptyFile(filePath, label) {
  if (!fs.existsSync(filePath) || !fs.statSync(filePath).isFile() || fs.statSync(filePath).size === 0) {
    throw new Error(`Missing or empty ${label}: ${filePath}`)
  }
}

function main() {
  const { values } = parseArgs({
    strict: true,
    allowPositionals: false,
    options: {
      'sdk-dir': { type: 'string' },
      'native-dir': { type: 'string' },
      'out-dir': { type: 'string' },
      version: { type: 'string' },
      license: { type: 'string' },
      'source-commit': { type: 'string' },
      'workflow-commit': { type: 'string' },
    },
  })
  if (!values['sdk-dir'] || !values['native-dir'] || !values['out-dir']) {
    throw new Error('Usage: prepare-ts-dist.cjs --sdk-dir DIR --native-dir DIR --out-dir DIR [--version VER] [--license FILE] [--source-commit SHA] [--workflow-commit SHA]')
  }
  for (const key of ['source-commit', 'workflow-commit']) {
    if (values[key] != null && !COMMIT_RE.test(values[key])) throw new Error(`Invalid --${key}: ${values[key]}`)
  }

  const sdkDir = path.resolve(values['sdk-dir'])
  const nativeDir = path.resolve(values['native-dir'])
  const outDir = path.resolve(values['out-dir'])
  const licensePath = values.license ? path.resolve(values.license) : null
  const rootPkgPath = path.join(sdkDir, 'package.json')
  const rootPkg = JSON.parse(fs.readFileSync(rootPkgPath, 'utf8'))
  if (rootPkg.private) throw new Error(`${rootPkgPath} has "private": true`)
  if ('tag' in rootPkg) throw new Error(`${rootPkgPath} must not declare top-level "tag"`)
  assertStrictPublishConfig(rootPkg, rootPkgPath)
  if ((rootPkg.napi?.packageName ?? rootPkg.name) !== '@bittensor/sdk' || rootPkg.napi?.binaryName !== 'bittensor_sdk') {
    throw new Error(`Unexpected napi config in ${rootPkgPath}`)
  }
  const targets = resolveTargets(rootPkgPath)
  const baseVersion = rootPkg.version
  const version = values.version ?? baseVersion
  const [baseOk, verOk] = semverBatch([['valid', baseVersion], ['valid', version]])
  if (!baseOk || !verOk) {
    throw new Error(`Invalid package version: base=${baseVersion}, target=${version}`)
  }

  const napiBin = path.join(sdkDir, 'node_modules', '.bin', 'napi')
  if (!fs.existsSync(napiBin)) {
    throw new Error(`@napi-rs/cli binary not found at ${napiBin}; run npm --prefix ${sdkDir} ci first`)
  }
  requireNonEmptyFile(path.join(nativeDir, 'native.cjs'), 'native.cjs')
  requireNonEmptyFile(path.join(nativeDir, 'native.generated.d.ts'), 'native.generated.d.ts')
  for (const target of targets) {
    requireNonEmptyFile(path.join(nativeDir, `bittensor_sdk.${target.platformArchABI}.node`), target.platformArchABI)
  }
  for (const entry of REQUIRED_MAIN_FILES) {
    const rel = entry.slice('package/'.length)
    if (rel !== 'package.json' && rel !== 'native.cjs' && rel !== 'native.generated.d.ts') {
      requireNonEmptyFile(path.join(sdkDir, rel), rel)
    }
  }
  if (licensePath) requireNonEmptyFile(licensePath, 'LICENSE')

  const workRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-stage-'))
  const stageDir = path.join(workRoot, 'root')
  const npmDir = path.join(workRoot, 'npm')
  const stageOutDir = path.join(workRoot, 'out')
  fs.mkdirSync(stageDir, { recursive: true })
  fs.mkdirSync(stageOutDir, { recursive: true })

  try {
    const sourceCommit = values['source-commit'] ?? null
    const stagedRootPkg = structuredClone(rootPkg)
    stagedRootPkg.version = version
    // Root-only npm `overrides` and monorepo build/guard `scripts` do not belong in published metadata (L15).
    delete stagedRootPkg.overrides
    delete stagedRootPkg.scripts
    // M8: embed the exact SDK source commit SHA in published tarball metadata so the npm-signed
    // SHA-512 digest durably binds rebuilt packages to the SDK source commit (even when watcher
    // provenance records a newer workflow commit on main).
    if (sourceCommit) stagedRootPkg.bittensorSourceCommit = sourceCommit
    fs.writeFileSync(path.join(stageDir, 'package.json'), `${JSON.stringify(stagedRootPkg, null, 2)}\n`)
    fs.cpSync(path.join(sdkDir, 'dist'), path.join(stageDir, 'dist'), { recursive: true })
    stripSourceMapComments(path.join(stageDir, 'dist'))
    fs.copyFileSync(path.join(nativeDir, 'native.cjs'), path.join(stageDir, 'native.cjs'))
    fs.copyFileSync(path.join(nativeDir, 'native.generated.d.ts'), path.join(stageDir, 'native.generated.d.ts'))
    fs.copyFileSync(path.join(sdkDir, 'README.md'), path.join(stageDir, 'README.md'))
    fs.copyFileSync(path.join(sdkDir, 'SHARED_POLICY.md'), path.join(stageDir, 'SHARED_POLICY.md'))
    if (licensePath) fs.copyFileSync(licensePath, path.join(stageDir, 'LICENSE'))
    hardenNativeLoader(path.join(stageDir, 'native.cjs'), baseVersion, version, targets)

    execFileSync(
      napiBin,
      ['create-npm-dirs', '--cwd', stageDir, '--package-json-path', 'package.json', '--npm-dir', npmDir],
      { stdio: 'inherit' },
    )

    const optionalDependencies = {}
    const manifestEntries = []
    const packOpts = { expectLicense: Boolean(licensePath), expectedSourceCommit: sourceCommit, targets }
    for (const target of targets) {
      optionalDependencies[target.name] = version
      const platformDir = path.join(npmDir, target.platformArchABI)
      const bin = `bittensor_sdk.${target.platformArchABI}.node`
      if (sourceCommit) {
        const platPkgPath = path.join(platformDir, 'package.json')
        const platPkg = JSON.parse(fs.readFileSync(platPkgPath, 'utf8'))
        platPkg.bittensorSourceCommit = sourceCommit
        fs.writeFileSync(platPkgPath, `${JSON.stringify(platPkg, null, 2)}\n`)
      }
      fs.copyFileSync(path.join(nativeDir, bin), path.join(platformDir, bin))
      if (licensePath) fs.copyFileSync(licensePath, path.join(platformDir, 'LICENSE'))
      manifestEntries.push(packAndRecord(platformDir, stageOutDir, target, version, packOpts))
    }

    stagedRootPkg.optionalDependencies = optionalDependencies
    fs.writeFileSync(path.join(stageDir, 'package.json'), `${JSON.stringify(stagedRootPkg, null, 2)}\n`)
    manifestEntries.push(
      packAndRecord(stageDir, stageOutDir, { name: '@bittensor/sdk', platformArchABI: null }, version, packOpts),
    )

    writeManifest(stageOutDir, {
      version,
      sourceCommit: values['source-commit'],
      workflowCommit: values['workflow-commit'],
      packages: manifestEntries,
    })
    commitStagedFiles(stageOutDir, outDir, manifestEntries.map((e) => e.filename), targets)
    for (const e of manifestEntries) {
      console.log(`packed ${e.name}@${e.version} -> ${e.filename} (${(e.bytes / 1048576).toFixed(2)} MiB)`)
    }
  } finally {
    fs.rmSync(workRoot, { recursive: true, force: true })
  }
}

main()
