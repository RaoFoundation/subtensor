#!/usr/bin/env node
'use strict'

/**
 * Stage and pack `@bittensor/sdk` and its 4 platform-specific native addon
 * packages into deterministic npm tarballs plus a verified `manifest.json`.
 *
 * Why optionalDependencies are injected here rather than committed in
 * `sdk/bittensor-ts/package.json`:
 *   npm 11 (shipped with Node 24) runs `validateLockfile` in `npm ci` against
 *   every entry in `idealTree.inventory`, including unresolved/unpublished
 *   optionalDependencies marked `inert`, causing `npm ci` to fail with
 *   `Missing: @bittensor/sdk-<platform>@ from lock file` before a version is
 *   published (and on every subsequent version bump). Injecting exact-version
 *   `optionalDependencies` from `napi.targets` at pack time mirrors
 *   `@napi-rs/cli`'s `napi pre-publish` and Python's `prepare-sdk-dist.py`.
 */

const crypto = require('node:crypto')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { execFileSync } = require('node:child_process')

const PRERELEASE_ID = '(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)'
const SEMVER_RE = new RegExp(
  `^(?:0|[1-9][0-9]*)\\.(?:0|[1-9][0-9]*)\\.(?:0|[1-9][0-9]*)(?:-${PRERELEASE_ID}(?:\\.${PRERELEASE_ID})*)?$`,
)
const EXPECTED_REPOSITORY_URL = 'git+https://github.com/RaoFoundation/subtensor.git'

const EXPECTED_TARGETS = [
  {
    triple: 'x86_64-unknown-linux-gnu',
    platformArchABI: 'linux-x64-gnu',
    os: ['linux'],
    cpu: ['x64'],
    libc: ['glibc'],
  },
  {
    triple: 'aarch64-unknown-linux-gnu',
    platformArchABI: 'linux-arm64-gnu',
    os: ['linux'],
    cpu: ['arm64'],
    libc: ['glibc'],
  },
  {
    triple: 'aarch64-apple-darwin',
    platformArchABI: 'darwin-arm64',
    os: ['darwin'],
    cpu: ['arm64'],
    libc: undefined,
  },
  {
    triple: 'x86_64-apple-darwin',
    platformArchABI: 'darwin-x64',
    os: ['darwin'],
    cpu: ['x64'],
    libc: undefined,
  },
]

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
  'package/dist/wasm/bittensor_core_wasm_bg.wasm',
  'package/dist/wasm/bittensor_core_wasm_bg.js',
  'package/README.md',
  'package/SHARED_POLICY.md',
]

function parseArgs(argv) {
  const args = {
    sdkDir: null,
    nativeDir: null,
    outDir: null,
    version: null,
    license: null,
    fallbackNpmDirs: false,
  }
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i]
    switch (flag) {
      case '--sdk-dir':
        args.sdkDir = argv[++i]
        break
      case '--native-dir':
        args.nativeDir = argv[++i]
        break
      case '--out-dir':
        args.outDir = argv[++i]
        break
      case '--version':
        args.version = argv[++i]
        break
      case '--license':
        args.license = argv[++i]
        break
      case '--fallback-npm-dirs':
        args.fallbackNpmDirs = true
        break
      default:
        throw new Error(`Unknown argument: ${flag}`)
    }
  }
  if (!args.sdkDir || !args.nativeDir || !args.outDir) {
    throw new Error(
      'Usage: prepare-ts-dist.cjs --sdk-dir DIR --native-dir DIR --out-dir DIR [--version VER] [--license FILE]',
    )
  }
  return args
}

function sha256File(filePath) {
  const hash = crypto.createHash('sha256')
  hash.update(fs.readFileSync(filePath))
  return hash.digest('hex')
}

function requireNonEmptyFile(filePath, label) {
  if (!fs.existsSync(filePath) || !fs.statSync(filePath).isFile() || fs.statSync(filePath).size === 0) {
    throw new Error(`Missing or empty ${label}: ${filePath}`)
  }
}

function listTarballEntries(tarballPath) {
  const output = execFileSync('tar', ['-tzf', tarballPath], { encoding: 'utf8' })
  return output
    .split('\n')
    .map((line) => line.trim())
    .filter(Boolean)
}

function readTarballFile(tarballPath, memberPath) {
  return execFileSync('tar', ['-xOzf', tarballPath, memberPath], {
    encoding: 'utf8',
  })
}

function readTarballPackageJson(tarballPath) {
  return JSON.parse(readTarballFile(tarballPath, 'package/package.json'))
}

function createPlatformDirsFallback(npmDir, rootPkg, binaryName, packageName) {
  for (const target of EXPECTED_TARGETS) {
    const targetDir = path.join(npmDir, target.platformArchABI)
    fs.mkdirSync(targetDir, { recursive: true })
    const binaryFileName = `${binaryName}.${target.platformArchABI}.node`
    const pkg = {
      name: `${packageName}-${target.platformArchABI}`,
      version: rootPkg.version,
      cpu: target.cpu,
      main: binaryFileName,
      files: [binaryFileName],
      description: rootPkg.description,
      license: rootPkg.license,
      engines: rootPkg.engines,
      repository: rootPkg.repository,
      publishConfig: {
        access: rootPkg.publishConfig?.access ?? 'public',
      },
      os: target.os,
    }
    if (target.libc) {
      pkg.libc = target.libc
    }
    fs.writeFileSync(path.join(targetDir, 'package.json'), `${JSON.stringify(pkg, null, 2)}\n`)
    fs.writeFileSync(
      path.join(targetDir, 'README.md'),
      `# \`${packageName}-${target.platformArchABI}\`\n\nThis is the **${target.triple}** binary for \`${packageName}\`\n`,
    )
  }
}

function createPlatformDirs(sdkDir, stageDir, npmDir, rootPkg, binaryName, packageName, fallback) {
  if (fallback) {
    createPlatformDirsFallback(npmDir, rootPkg, binaryName, packageName)
    return
  }
  const napiBin = path.join(sdkDir, 'node_modules', '.bin', 'napi')
  if (!fs.existsSync(napiBin)) {
    throw new Error(`@napi-rs/cli binary not found at ${napiBin}; run npm --prefix ${sdkDir} ci first`)
  }
  execFileSync(
    napiBin,
    [
      'create-npm-dirs',
      '--cwd',
      stageDir,
      '--package-json-path',
      'package.json',
      '--npm-dir',
      npmDir,
    ],
    { stdio: 'inherit' },
  )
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

function assertArraysEqual(actual, expected, label) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error(`${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`)
  }
}

function verifyPlatformTarball(tarballPath, packageName, binaryName, target, version, expectLicense) {
  const entries = listTarballEntries(tarballPath)
  const entrySet = new Set(entries)
  const binaryFile = `${binaryName}.${target.platformArchABI}.node`
  const binaryEntry = `package/${binaryFile}`
  for (const required of ['package/package.json', 'package/README.md', binaryEntry]) {
    if (!entrySet.has(required)) {
      throw new Error(`${path.basename(tarballPath)} is missing required entry ${required}`)
    }
  }
  if (expectLicense && !entrySet.has('package/LICENSE')) {
    throw new Error(`${path.basename(tarballPath)} is missing package/LICENSE`)
  }

  const pkg = readTarballPackageJson(tarballPath)
  const expectedName = `${packageName}-${target.platformArchABI}`
  if (pkg.name !== expectedName) {
    throw new Error(`${tarballPath}: expected name ${expectedName}, got ${pkg.name}`)
  }
  if (pkg.version !== version) {
    throw new Error(`${tarballPath}: expected version ${version}, got ${pkg.version}`)
  }
  if (pkg.private) {
    throw new Error(`${tarballPath}: package must not be private`)
  }
  if (pkg.publishConfig?.access !== 'public') {
    throw new Error(`${tarballPath}: publishConfig.access must be "public"`)
  }
  if (pkg.main !== binaryFile) {
    throw new Error(`${tarballPath}: expected main ${binaryFile}, got ${pkg.main}`)
  }
  if (pkg.license !== 'Apache-2.0') {
    throw new Error(`${tarballPath}: expected license Apache-2.0, got ${pkg.license}`)
  }
  if (pkg.engines?.node !== '>=22') {
    throw new Error(`${tarballPath}: expected engines.node ">=22", got ${JSON.stringify(pkg.engines)}`)
  }
  if (pkg.repository?.url !== EXPECTED_REPOSITORY_URL) {
    throw new Error(
      `${tarballPath}: expected repository.url ${EXPECTED_REPOSITORY_URL}, got ${JSON.stringify(pkg.repository)}`,
    )
  }
  assertArraysEqual(pkg.os, target.os, `${expectedName} os`)
  assertArraysEqual(pkg.cpu, target.cpu, `${expectedName} cpu`)
  if (target.libc) {
    assertArraysEqual(pkg.libc, target.libc, `${expectedName} libc`)
  } else if (pkg.libc !== undefined) {
    throw new Error(`${expectedName} libc: expected undefined, got ${JSON.stringify(pkg.libc)}`)
  }
}

function verifyMainTarball(tarballPath, packageName, version, expectedOptionalDeps, expectLicense) {
  const entries = listTarballEntries(tarballPath)
  const entrySet = new Set(entries)
  for (const required of REQUIRED_MAIN_FILES) {
    if (!entrySet.has(required)) {
      throw new Error(`${path.basename(tarballPath)} is missing required entry ${required}`)
    }
  }
  if (expectLicense && !entrySet.has('package/LICENSE')) {
    throw new Error(`${path.basename(tarballPath)} is missing package/LICENSE`)
  }
  const strayNode = entries.filter((entry) => entry.endsWith('.node'))
  if (strayNode.length > 0) {
    throw new Error(
      `${path.basename(tarballPath)} must not bundle native .node binaries: ${strayNode.join(', ')}`,
    )
  }
  const strayMaps = entries.filter((entry) => entry.endsWith('.map'))
  if (strayMaps.length > 0) {
    throw new Error(
      `${path.basename(tarballPath)} must not bundle sourcemap/declarationMap files: ${strayMaps.join(', ')}`,
    )
  }

  const pkg = readTarballPackageJson(tarballPath)
  if (pkg.name !== packageName) {
    throw new Error(`${tarballPath}: expected name ${packageName}, got ${pkg.name}`)
  }
  if (pkg.version !== version) {
    throw new Error(`${tarballPath}: expected version ${version}, got ${pkg.version}`)
  }
  if (pkg.private) {
    throw new Error(`${tarballPath}: package must not be private`)
  }
  if (pkg.publishConfig?.access !== 'public') {
    throw new Error(`${tarballPath}: publishConfig.access must be "public"`)
  }
  if (pkg.repository?.url !== EXPECTED_REPOSITORY_URL) {
    throw new Error(
      `${tarballPath}: expected repository.url ${EXPECTED_REPOSITORY_URL}, got ${JSON.stringify(pkg.repository)}`,
    )
  }
  const actualOpt = pkg.optionalDependencies ?? {}
  if (JSON.stringify(Object.keys(actualOpt).sort()) !== JSON.stringify(Object.keys(expectedOptionalDeps).sort())) {
    throw new Error(
      `${tarballPath}: optionalDependencies keys mismatch: got ${JSON.stringify(actualOpt)}`,
    )
  }
  for (const [depName, depVer] of Object.entries(expectedOptionalDeps)) {
    if (actualOpt[depName] !== depVer) {
      throw new Error(
        `${tarballPath}: optionalDependencies[${depName}] is ${actualOpt[depName]}, expected ${depVer}`,
      )
    }
  }

  const loader = readTarballFile(tarballPath, 'package/native.cjs')
  if (!loader.includes(`bindingPackageVersion !== '${version}'`)) {
    throw new Error(`${tarballPath}: package/native.cjs is missing version check for ${version}`)
  }
  if (!loader.includes(`expected ${version} but got`)) {
    throw new Error(`${tarballPath}: package/native.cjs is missing version error message for ${version}`)
  }
  for (const depName of Object.keys(expectedOptionalDeps)) {
    if (!loader.includes(depName)) {
      throw new Error(`${tarballPath}: package/native.cjs does not reference ${depName}`)
    }
  }
}

function updateNativeLoaderVersion(loaderPath, fromVersion, toVersion) {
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
  const updated = source
    .replaceAll(checkNeedle, `bindingPackageVersion !== '${toVersion}'`)
    .replaceAll(msgNeedle, `expected ${toVersion} but got`)
  fs.writeFileSync(loaderPath, updated)
}

function cleanOutDir(outDir) {
  fs.mkdirSync(outDir, { recursive: true })
  for (const name of fs.readdirSync(outDir)) {
    if (name === 'manifest.json' || name.endsWith('.tgz')) {
      fs.rmSync(path.join(outDir, name), { force: true })
    }
  }
}

function main() {
  const args = parseArgs(process.argv.slice(2))
  const sdkDir = path.resolve(args.sdkDir)
  const nativeDir = path.resolve(args.nativeDir)
  const outDir = path.resolve(args.outDir)
  const licensePath = args.license ? path.resolve(args.license) : null

  const rootPkgPath = path.join(sdkDir, 'package.json')
  const rootPkg = JSON.parse(fs.readFileSync(rootPkgPath, 'utf8'))
  if (rootPkg.private) {
    throw new Error(`${rootPkgPath} has "private": true; refusing to pack for npm`)
  }
  if (rootPkg.publishConfig?.access !== 'public') {
    throw new Error(`${rootPkgPath} must declare publishConfig.access = "public"`)
  }
  const packageName = rootPkg.napi?.packageName ?? rootPkg.name
  const binaryName = rootPkg.napi?.binaryName
  if (packageName !== '@bittensor/sdk' || binaryName !== 'bittensor_sdk') {
    throw new Error(
      `Unexpected napi config in ${rootPkgPath}: packageName=${packageName}, binaryName=${binaryName}`,
    )
  }
  const configuredTargets = rootPkg.napi?.targets ?? []
  assertArraysEqual(
    configuredTargets,
    EXPECTED_TARGETS.map((t) => t.triple),
    'package.json napi.targets',
  )

  const baseVersion = rootPkg.version
  if (!SEMVER_RE.test(baseVersion)) {
    throw new Error(`Invalid package.json version: ${baseVersion}`)
  }
  const version = args.version ?? baseVersion
  if (!SEMVER_RE.test(version)) {
    throw new Error(`Invalid package version: ${version}`)
  }

  // Verify all build inputs exist before staging.
  const nativeLoaderSrc = path.join(nativeDir, 'native.cjs')
  const nativeDtsSrc = path.join(nativeDir, 'native.generated.d.ts')
  requireNonEmptyFile(nativeLoaderSrc, 'native.cjs')
  requireNonEmptyFile(nativeDtsSrc, 'native.generated.d.ts')
  for (const target of EXPECTED_TARGETS) {
    requireNonEmptyFile(
      path.join(nativeDir, `${binaryName}.${target.platformArchABI}.node`),
      `native binary for ${target.platformArchABI}`,
    )
  }
  for (const rel of [
    'dist/index.js',
    'dist/index.mjs',
    'dist/index.d.ts',
    'dist/browser.mjs',
    'dist/browser.d.ts',
    'dist/extension-dapp.js',
    'dist/wasm/bittensor_core_wasm_bg.wasm',
    'dist/wasm/bittensor_core_wasm_bg.js',
    'README.md',
    'SHARED_POLICY.md',
  ]) {
    requireNonEmptyFile(path.join(sdkDir, rel), rel)
  }
  if (licensePath) {
    requireNonEmptyFile(licensePath, 'LICENSE')
  }

  cleanOutDir(outDir)
  const workRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-stage-'))
  const stageDir = path.join(workRoot, 'root')
  const npmDir = path.join(workRoot, 'npm')
  fs.mkdirSync(stageDir, { recursive: true })

  try {
    const stagedRootPkg = structuredClone(rootPkg)
    stagedRootPkg.version = version

    // Stage root package files cleanly (never copying any stray *.node files).
    fs.writeFileSync(
      path.join(stageDir, 'package.json'),
      `${JSON.stringify(stagedRootPkg, null, 2)}\n`,
    )
    fs.cpSync(path.join(sdkDir, 'dist'), path.join(stageDir, 'dist'), { recursive: true })
    fs.copyFileSync(nativeLoaderSrc, path.join(stageDir, 'native.cjs'))
    fs.copyFileSync(nativeDtsSrc, path.join(stageDir, 'native.generated.d.ts'))
    fs.copyFileSync(path.join(sdkDir, 'README.md'), path.join(stageDir, 'README.md'))
    fs.copyFileSync(path.join(sdkDir, 'SHARED_POLICY.md'), path.join(stageDir, 'SHARED_POLICY.md'))
    if (licensePath) {
      fs.copyFileSync(licensePath, path.join(stageDir, 'LICENSE'))
    }
    updateNativeLoaderVersion(path.join(stageDir, 'native.cjs'), baseVersion, version)

    // Generate the 4 per-platform package directories via `@napi-rs/cli`.
    createPlatformDirs(sdkDir, stageDir, npmDir, stagedRootPkg, binaryName, packageName, args.fallbackNpmDirs)

    const optionalDependencies = {}
    const manifestEntries = []

    // Pack the 4 platform packages first (exact publish order).
    for (const target of EXPECTED_TARGETS) {
      const platformPkgName = `${packageName}-${target.platformArchABI}`
      optionalDependencies[platformPkgName] = version
      const platformDir = path.join(npmDir, target.platformArchABI)
      const binaryFile = `${binaryName}.${target.platformArchABI}.node`
      fs.copyFileSync(path.join(nativeDir, binaryFile), path.join(platformDir, binaryFile))
      if (licensePath) {
        fs.copyFileSync(licensePath, path.join(platformDir, 'LICENSE'))
      }

      const tarballPath = packDirectory(platformDir, outDir)
      verifyPlatformTarball(tarballPath, packageName, binaryName, target, version, Boolean(licensePath))
      manifestEntries.push({
        name: platformPkgName,
        version,
        platformArchABI: target.platformArchABI,
        filename: path.basename(tarballPath),
        sha256: sha256File(tarballPath),
        bytes: fs.statSync(tarballPath).size,
      })
    }

    // Stamp exact-version optionalDependencies onto the staged root package.json and pack last.
    stagedRootPkg.optionalDependencies = optionalDependencies
    fs.writeFileSync(
      path.join(stageDir, 'package.json'),
      `${JSON.stringify(stagedRootPkg, null, 2)}\n`,
    )
    const mainTarballPath = packDirectory(stageDir, outDir)
    verifyMainTarball(
      mainTarballPath,
      packageName,
      version,
      optionalDependencies,
      Boolean(licensePath),
    )
    manifestEntries.push({
      name: packageName,
      version,
      platformArchABI: null,
      filename: path.basename(mainTarballPath),
      sha256: sha256File(mainTarballPath),
      bytes: fs.statSync(mainTarballPath).size,
    })

    const manifest = {
      schema: 1,
      version,
      packages: manifestEntries,
    }
    fs.writeFileSync(
      path.join(outDir, 'manifest.json'),
      `${JSON.stringify(manifest, null, 2)}\n`,
    )

    for (const entry of manifestEntries) {
      const mib = (entry.bytes / (1024 * 1024)).toFixed(2)
      console.log(`packed ${entry.name}@${entry.version} -> ${entry.filename} (${mib} MiB)`)
    }
  } finally {
    fs.rmSync(workRoot, { recursive: true, force: true })
  }
}

main()
