#!/usr/bin/env node
'use strict'

/**
 * Stage and pack `@bittensor/sdk` and its 4 platform native addon packages into
 * verified npm tarballs plus a `manifest.json`.
 *
 * `optionalDependencies` are injected here at pack time (mirroring `napi
 * pre-publish` and Python's `prepare-sdk-dist.py`) because npm 11's `npm ci`
 * fails lockfile validation on unpublished `optionalDependencies`.
 */

const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { execFileSync } = require('node:child_process')
const {
  COMMIT_RE,
  EXPECTED_PACKAGES,
  EXPECTED_TARGETS,
  REQUIRED_MAIN_FILES,
  SEMVER_RE,
  assertArraysEqual,
  assertStrictPublishConfig,
  cleanOutDir,
  packDirectory,
  rewriteNativeLoaderVersion,
  sha256File,
  verifyTarball,
} = require('./ts-dist-lib.cjs')

function parseArgs(argv) {
  const args = {
    sdkDir: null,
    nativeDir: null,
    outDir: null,
    version: null,
    license: null,
    sourceCommit: null,
    workflowCommit: null,
    fallbackNpmDirs: false,
  }
  for (let i = 0; i < argv.length; i += 1) {
    switch (argv[i]) {
      case '--sdk-dir': args.sdkDir = argv[++i]; break
      case '--native-dir': args.nativeDir = argv[++i]; break
      case '--out-dir': args.outDir = argv[++i]; break
      case '--version': args.version = argv[++i]; break
      case '--license': args.license = argv[++i]; break
      case '--source-commit': args.sourceCommit = argv[++i]; break
      case '--workflow-commit': args.workflowCommit = argv[++i]; break
      case '--fallback-npm-dirs': args.fallbackNpmDirs = true; break
      default: throw new Error(`Unknown argument: ${argv[i]}`)
    }
  }
  if (!args.sdkDir || !args.nativeDir || !args.outDir) {
    throw new Error(
      'Usage: prepare-ts-dist.cjs --sdk-dir DIR --native-dir DIR --out-dir DIR [--version VER] [--license FILE] [--source-commit SHA] [--workflow-commit SHA]',
    )
  }
  for (const [k, v] of [['--source-commit', args.sourceCommit], ['--workflow-commit', args.workflowCommit]]) {
    if (v != null && !COMMIT_RE.test(v)) throw new Error(`Invalid ${k}: ${v}`)
  }
  return args
}

function requireNonEmptyFile(filePath, label) {
  if (!fs.existsSync(filePath) || !fs.statSync(filePath).isFile() || fs.statSync(filePath).size === 0) {
    throw new Error(`Missing or empty ${label}: ${filePath}`)
  }
}

function createPlatformDirs(sdkDir, stageDir, npmDir, rootPkg, fallback) {
  if (fallback) {
    for (const target of EXPECTED_TARGETS) {
      const targetDir = path.join(npmDir, target.platformArchABI)
      fs.mkdirSync(targetDir, { recursive: true })
      const bin = `bittensor_sdk.${target.platformArchABI}.node`
      const pkg = {
        name: target.name,
        version: rootPkg.version,
        cpu: target.cpu,
        main: bin,
        files: [bin],
        description: rootPkg.description,
        license: rootPkg.license,
        engines: rootPkg.engines,
        repository: rootPkg.repository,
        publishConfig: { access: 'public' },
        os: target.os,
        ...(target.libc ? { libc: target.libc } : {}),
      }
      fs.writeFileSync(path.join(targetDir, 'package.json'), `${JSON.stringify(pkg, null, 2)}\n`)
      fs.writeFileSync(
        path.join(targetDir, 'README.md'),
        `# \`${target.name}\`\n\nThis is the **${target.triple}** binary for \`@bittensor/sdk\`\n`,
      )
    }
    return
  }
  const napiBin = path.join(sdkDir, 'node_modules', '.bin', 'napi')
  if (!fs.existsSync(napiBin)) {
    throw new Error(`@napi-rs/cli binary not found at ${napiBin}; run npm --prefix ${sdkDir} ci first`)
  }
  execFileSync(
    napiBin,
    ['create-npm-dirs', '--cwd', stageDir, '--package-json-path', 'package.json', '--npm-dir', npmDir],
    { stdio: 'inherit' },
  )
}

function main() {
  const args = parseArgs(process.argv.slice(2))
  const sdkDir = path.resolve(args.sdkDir)
  const nativeDir = path.resolve(args.nativeDir)
  const outDir = path.resolve(args.outDir)
  const licensePath = args.license ? path.resolve(args.license) : null

  const rootPkgPath = path.join(sdkDir, 'package.json')
  const rootPkg = JSON.parse(fs.readFileSync(rootPkgPath, 'utf8'))
  if (rootPkg.private) throw new Error(`${rootPkgPath} has "private": true`)
  assertStrictPublishConfig(rootPkg, rootPkgPath)
  if ((rootPkg.napi?.packageName ?? rootPkg.name) !== '@bittensor/sdk' || rootPkg.napi?.binaryName !== 'bittensor_sdk') {
    throw new Error(`Unexpected napi config in ${rootPkgPath}`)
  }
  assertArraysEqual(rootPkg.napi?.targets ?? [], EXPECTED_TARGETS.map((t) => t.triple), 'napi.targets')

  const baseVersion = rootPkg.version
  const version = args.version ?? baseVersion
  if (!SEMVER_RE.test(baseVersion) || !SEMVER_RE.test(version)) {
    throw new Error(`Invalid package version: base=${baseVersion}, target=${version}`)
  }

  requireNonEmptyFile(path.join(nativeDir, 'native.cjs'), 'native.cjs')
  requireNonEmptyFile(path.join(nativeDir, 'native.generated.d.ts'), 'native.generated.d.ts')
  for (const target of EXPECTED_TARGETS) {
    requireNonEmptyFile(path.join(nativeDir, `bittensor_sdk.${target.platformArchABI}.node`), target.platformArchABI)
  }
  for (const entry of REQUIRED_MAIN_FILES) {
    const rel = entry.slice('package/'.length)
    if (rel === 'package.json' || rel === 'native.cjs' || rel === 'native.generated.d.ts') continue
    requireNonEmptyFile(path.join(sdkDir, rel), rel)
  }
  if (licensePath) requireNonEmptyFile(licensePath, 'LICENSE')

  cleanOutDir(outDir)
  const workRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-stage-'))
  const stageDir = path.join(workRoot, 'root')
  const npmDir = path.join(workRoot, 'npm')
  fs.mkdirSync(stageDir, { recursive: true })

  try {
    const stagedRootPkg = structuredClone(rootPkg)
    stagedRootPkg.version = version
    fs.writeFileSync(path.join(stageDir, 'package.json'), `${JSON.stringify(stagedRootPkg, null, 2)}\n`)
    fs.cpSync(path.join(sdkDir, 'dist'), path.join(stageDir, 'dist'), { recursive: true })
    fs.copyFileSync(path.join(nativeDir, 'native.cjs'), path.join(stageDir, 'native.cjs'))
    fs.copyFileSync(path.join(nativeDir, 'native.generated.d.ts'), path.join(stageDir, 'native.generated.d.ts'))
    fs.copyFileSync(path.join(sdkDir, 'README.md'), path.join(stageDir, 'README.md'))
    fs.copyFileSync(path.join(sdkDir, 'SHARED_POLICY.md'), path.join(stageDir, 'SHARED_POLICY.md'))
    if (licensePath) fs.copyFileSync(licensePath, path.join(stageDir, 'LICENSE'))
    rewriteNativeLoaderVersion(path.join(stageDir, 'native.cjs'), baseVersion, version)

    createPlatformDirs(sdkDir, stageDir, npmDir, stagedRootPkg, args.fallbackNpmDirs)

    const optionalDependencies = {}
    const manifestEntries = []
    for (const target of EXPECTED_TARGETS) {
      optionalDependencies[target.name] = version
      const platformDir = path.join(npmDir, target.platformArchABI)
      const bin = `bittensor_sdk.${target.platformArchABI}.node`
      fs.copyFileSync(path.join(nativeDir, bin), path.join(platformDir, bin))
      if (licensePath) fs.copyFileSync(licensePath, path.join(platformDir, 'LICENSE'))
      const tgz = packDirectory(platformDir, outDir)
      verifyTarball(tgz, target, version, { expectLicense: Boolean(licensePath) })
      manifestEntries.push({
        name: target.name,
        version,
        platformArchABI: target.platformArchABI,
        filename: path.basename(tgz),
        sha256: sha256File(tgz),
        bytes: fs.statSync(tgz).size,
      })
    }

    stagedRootPkg.optionalDependencies = optionalDependencies
    fs.writeFileSync(path.join(stageDir, 'package.json'), `${JSON.stringify(stagedRootPkg, null, 2)}\n`)
    const mainTgz = packDirectory(stageDir, outDir)
    verifyTarball(mainTgz, EXPECTED_PACKAGES[4], version, {
      expectLicense: Boolean(licensePath),
      checkMainFiles: true,
    })
    manifestEntries.push({
      name: '@bittensor/sdk',
      version,
      platformArchABI: null,
      filename: path.basename(mainTgz),
      sha256: sha256File(mainTgz),
      bytes: fs.statSync(mainTgz).size,
    })

    const manifest = {
      schema: 1,
      version,
      ...(args.sourceCommit ? { sourceCommit: args.sourceCommit.toLowerCase() } : {}),
      ...(args.workflowCommit ? { workflowCommit: args.workflowCommit.toLowerCase() } : {}),
      packages: manifestEntries,
    }
    fs.writeFileSync(path.join(outDir, 'manifest.json'), `${JSON.stringify(manifest, null, 2)}\n`)
    for (const e of manifestEntries) {
      console.log(`packed ${e.name}@${e.version} -> ${e.filename} (${(e.bytes / 1048576).toFixed(2)} MiB)`)
    }
  } finally {
    fs.rmSync(workRoot, { recursive: true, force: true })
  }
}

main()
