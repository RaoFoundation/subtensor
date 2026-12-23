#!/usr/bin/env node
'use strict'

/**
 * Relabel a verified stable `@bittensor/sdk` tarball set (5 tarballs + manifest)
 * to a prerelease RC version (e.g. `0.1.0-rc.123`) without rebuilding Rust/WASM.
 * Mirrors `.github/scripts/relabel-core-dist.py`.
 */

const crypto = require('node:crypto')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { execFileSync } = require('node:child_process')

const PRERELEASE_ID = '(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)'
const STABLE_SEMVER_RE = /^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$/
const PRERELEASE_RE = new RegExp(
  `^(?:0|[1-9][0-9]*)\\.(?:0|[1-9][0-9]*)\\.(?:0|[1-9][0-9]*)-${PRERELEASE_ID}(?:\\.${PRERELEASE_ID})*$`,
)
const SHA256_RE = /^[0-9a-f]{64}$/i
const EXPECTED_REPOSITORY_URL = 'git+https://github.com/RaoFoundation/subtensor.git'

const EXPECTED_PACKAGES = [
  {
    name: '@bittensor/sdk-linux-x64-gnu',
    platformArchABI: 'linux-x64-gnu',
    os: ['linux'],
    cpu: ['x64'],
    libc: ['glibc'],
  },
  {
    name: '@bittensor/sdk-linux-arm64-gnu',
    platformArchABI: 'linux-arm64-gnu',
    os: ['linux'],
    cpu: ['arm64'],
    libc: ['glibc'],
  },
  {
    name: '@bittensor/sdk-darwin-arm64',
    platformArchABI: 'darwin-arm64',
    os: ['darwin'],
    cpu: ['arm64'],
    libc: undefined,
  },
  {
    name: '@bittensor/sdk-darwin-x64',
    platformArchABI: 'darwin-x64',
    os: ['darwin'],
    cpu: ['x64'],
    libc: undefined,
  },
  {
    name: '@bittensor/sdk',
    platformArchABI: null,
    os: undefined,
    cpu: undefined,
    libc: undefined,
  },
]
const EXPECTED_ORDER = EXPECTED_PACKAGES.map((p) => p.name)
const PLATFORM_NAMES = EXPECTED_ORDER.slice(0, 4)

function parseArgs(argv) {
  const args = {
    inDir: null,
    outDir: null,
    version: null,
    expectedManifestSha256: null,
  }
  for (let i = 0; i < argv.length; i += 1) {
    switch (argv[i]) {
      case '--in-dir':
        args.inDir = argv[++i]
        break
      case '--out-dir':
        args.outDir = argv[++i]
        break
      case '--version':
        args.version = argv[++i]
        break
      case '--expected-manifest-sha256':
        args.expectedManifestSha256 = argv[++i]
        break
      default:
        throw new Error(`Unknown argument: ${argv[i]}`)
    }
  }
  if (!args.inDir || !args.outDir || !args.version) {
    throw new Error(
      'Usage: relabel-ts-dist.cjs --in-dir DIR --out-dir DIR --version X.Y.Z-rc.N [--expected-manifest-sha256 HEX]',
    )
  }
  if (args.expectedManifestSha256 != null && !SHA256_RE.test(args.expectedManifestSha256)) {
    throw new Error(`Invalid --expected-manifest-sha256 value: ${args.expectedManifestSha256}`)
  }
  return args
}

function sha256File(filePath) {
  const hash = crypto.createHash('sha256')
  hash.update(fs.readFileSync(filePath))
  return hash.digest('hex')
}

function assertSafeTarball(tarballPath) {
  const verbose = execFileSync('tar', ['-tvzf', tarballPath], { encoding: 'utf8' })
    .split('\n')
    .filter(Boolean)
  for (const line of verbose) {
    const mode = line[0]
    if (mode !== '-' && mode !== 'd') {
      throw new Error(`Refusing non-regular tar entry in ${path.basename(tarballPath)}: ${line}`)
    }
  }
  const entries = execFileSync('tar', ['-tzf', tarballPath], { encoding: 'utf8' })
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean)
  for (const entry of entries) {
    if (entry.startsWith('/') || entry.includes('\\') || entry.includes('\0')) {
      throw new Error(`Refusing unsafe tar path in ${path.basename(tarballPath)}: ${entry}`)
    }
    const normalized = entry.replace(/^\.\//, '')
    const segments = normalized.split('/').filter(Boolean)
    if (segments.includes('..')) {
      throw new Error(`Refusing path-traversal tar entry in ${path.basename(tarballPath)}: ${entry}`)
    }
    if (segments[0] !== 'package') {
      throw new Error(`Unexpected tar root in ${path.basename(tarballPath)}: ${entry}`)
    }
  }
  return entries
}

function assertArraysEqual(actual, expected, label) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error(`${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`)
  }
}

function verifyRepackedTarball(tarballPath, spec, version) {
  const entries = assertSafeTarball(tarballPath)
  const entrySet = new Set(entries)
  const pkg = JSON.parse(
    execFileSync('tar', ['-xOzf', tarballPath, 'package/package.json'], { encoding: 'utf8' }),
  )
  if (pkg.name !== spec.name || pkg.version !== version) {
    throw new Error(
      `Repacked ${path.basename(tarballPath)} metadata ${pkg.name}@${pkg.version} != ${spec.name}@${version}`,
    )
  }
  if (pkg.private || pkg.publishConfig?.access !== 'public') {
    throw new Error(`Repacked ${path.basename(tarballPath)} is not configured for public publish`)
  }
  if (pkg.repository?.url !== EXPECTED_REPOSITORY_URL) {
    throw new Error(`Repacked ${path.basename(tarballPath)} has unexpected repository.url`)
  }

  if (spec.name === '@bittensor/sdk') {
    const strayNode = entries.filter((e) => e.endsWith('.node'))
    if (strayNode.length > 0) {
      throw new Error(`Repacked @bittensor/sdk must not bundle .node files: ${strayNode.join(', ')}`)
    }
    const strayMaps = entries.filter((e) => e.endsWith('.map'))
    if (strayMaps.length > 0) {
      throw new Error(`Repacked @bittensor/sdk must not bundle .map files: ${strayMaps.join(', ')}`)
    }
    const optDeps = pkg.optionalDependencies ?? {}
    if (JSON.stringify(Object.keys(optDeps).sort()) !== JSON.stringify([...PLATFORM_NAMES].sort())) {
      throw new Error(`Repacked @bittensor/sdk optionalDependencies keys mismatch: ${JSON.stringify(optDeps)}`)
    }
    for (const depName of PLATFORM_NAMES) {
      if (optDeps[depName] !== version) {
        throw new Error(`Repacked @bittensor/sdk optionalDependencies[${depName}] != ${version}`)
      }
    }
    const loader = execFileSync('tar', ['-xOzf', tarballPath, 'package/native.cjs'], {
      encoding: 'utf8',
    })
    if (!loader.includes(`bindingPackageVersion !== '${version}'`)) {
      throw new Error(`Repacked @bittensor/sdk native.cjs missing version check for ${version}`)
    }
    if (!loader.includes(`expected ${version} but got`)) {
      throw new Error(`Repacked @bittensor/sdk native.cjs missing version message for ${version}`)
    }
    for (const depName of PLATFORM_NAMES) {
      if (!loader.includes(depName)) {
        throw new Error(`Repacked @bittensor/sdk native.cjs missing reference to ${depName}`)
      }
    }
  } else {
    const binaryEntry = `package/bittensor_sdk.${spec.platformArchABI}.node`
    if (!entrySet.has(binaryEntry)) {
      throw new Error(`Repacked ${path.basename(tarballPath)} missing ${binaryEntry}`)
    }
    assertArraysEqual(pkg.os, spec.os, `${spec.name} os`)
    assertArraysEqual(pkg.cpu, spec.cpu, `${spec.name} cpu`)
    if (spec.libc) {
      assertArraysEqual(pkg.libc, spec.libc, `${spec.name} libc`)
    } else if (pkg.libc !== undefined) {
      throw new Error(`${spec.name} libc: expected undefined, got ${JSON.stringify(pkg.libc)}`)
    }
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

function main() {
  const args = parseArgs(process.argv.slice(2))
  if (!PRERELEASE_RE.test(args.version)) {
    throw new Error(`RC version must be a valid SemVer 2.0.0 prerelease (got ${args.version})`)
  }

  const inDir = path.resolve(args.inDir)
  const outDir = path.resolve(args.outDir)
  const manifestPath = path.join(inDir, 'manifest.json')
  if (args.expectedManifestSha256 != null) {
    const actualManifestSha = sha256File(manifestPath)
    if (actualManifestSha !== args.expectedManifestSha256.toLowerCase()) {
      throw new Error(
        `Input manifest.json SHA-256 mismatch: expected ${args.expectedManifestSha256.toLowerCase()}, got ${actualManifestSha}`,
      )
    }
  }

  const inputManifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'))
  if (inputManifest.schema !== 1 || !Array.isArray(inputManifest.packages)) {
    throw new Error('Invalid input manifest.json')
  }
  const names = inputManifest.packages.map((p) => p.name)
  if (JSON.stringify(names) !== JSON.stringify(EXPECTED_ORDER)) {
    throw new Error(`Unexpected manifest package order: ${JSON.stringify(names)}`)
  }
  const baseVersion = inputManifest.version
  if (typeof baseVersion !== 'string' || !STABLE_SEMVER_RE.test(baseVersion)) {
    throw new Error(`Input manifest version must be stable SemVer X.Y.Z (got ${baseVersion})`)
  }
  if (!args.version.startsWith(`${baseVersion}-`)) {
    throw new Error(`RC version ${args.version} does not match stable base version ${baseVersion}`)
  }

  cleanOutDir(outDir)
  const stageRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-relabel-'))
  try {
    const outPackages = []
    for (let idx = 0; idx < inputManifest.packages.length; idx += 1) {
      const entry = inputManifest.packages[idx]
      const spec = EXPECTED_PACKAGES[idx]
      if (entry.platformArchABI !== spec.platformArchABI) {
        throw new Error(
          `Invalid platformArchABI for ${entry.name}: expected ${JSON.stringify(spec.platformArchABI)}, got ${JSON.stringify(entry.platformArchABI)}`,
        )
      }
      if (
        typeof entry.filename !== 'string' ||
        entry.filename.length === 0 ||
        entry.filename.includes('/') ||
        entry.filename.includes('\\')
      ) {
        throw new Error(`Invalid filename in manifest: ${JSON.stringify(entry.filename)}`)
      }
      const srcTarball = path.join(inDir, entry.filename)
      if (path.dirname(srcTarball) !== inDir) {
        throw new Error(`Manifest filename escapes input directory: ${entry.filename}`)
      }
      const srcSize = fs.statSync(srcTarball).size
      if (entry.bytes !== srcSize) {
        throw new Error(`Size mismatch for ${entry.filename}: manifest=${entry.bytes}, actual=${srcSize}`)
      }
      const actualSha = sha256File(srcTarball)
      if (actualSha !== entry.sha256) {
        throw new Error(`Checksum mismatch for ${entry.filename}: ${actualSha} != ${entry.sha256}`)
      }

      assertSafeTarball(srcTarball)

      const pkgStage = path.join(stageRoot, entry.platformArchABI ?? 'root')
      fs.mkdirSync(pkgStage, { recursive: true })
      execFileSync('tar', ['-xzf', srcTarball, '-C', pkgStage])
      const pkgDir = path.join(pkgStage, 'package')
      const pkgJsonPath = path.join(pkgDir, 'package.json')
      const pkg = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8'))
      if (pkg.name !== entry.name || pkg.version !== baseVersion) {
        throw new Error(`Unexpected package metadata in ${entry.filename}: ${pkg.name}@${pkg.version}`)
      }
      pkg.version = args.version
      if (entry.name === '@bittensor/sdk') {
        if (!pkg.optionalDependencies || typeof pkg.optionalDependencies !== 'object') {
          throw new Error('Root package is missing optionalDependencies')
        }
        if (Object.keys(pkg.optionalDependencies).length !== PLATFORM_NAMES.length) {
          throw new Error(
            `Expected exactly ${PLATFORM_NAMES.length} optionalDependencies, got ${JSON.stringify(pkg.optionalDependencies)}`,
          )
        }
        for (const depName of PLATFORM_NAMES) {
          if (pkg.optionalDependencies[depName] !== baseVersion) {
            throw new Error(
              `Expected optionalDependencies[${depName}] === ${baseVersion}, got ${pkg.optionalDependencies[depName]}`,
            )
          }
          pkg.optionalDependencies[depName] = args.version
        }
        const loaderPath = path.join(pkgDir, 'native.cjs')
        const loader = fs.readFileSync(loaderPath, 'utf8')
        const checkNeedle = `bindingPackageVersion !== '${baseVersion}'`
        const msgNeedle = `expected ${baseVersion} but got`
        if (!loader.includes(checkNeedle)) {
          throw new Error(`native.cjs is missing expected version check ${JSON.stringify(checkNeedle)}`)
        }
        if (!loader.includes(msgNeedle)) {
          throw new Error(`native.cjs is missing expected version message ${JSON.stringify(msgNeedle)}`)
        }
        fs.writeFileSync(
          loaderPath,
          loader
            .replaceAll(checkNeedle, `bindingPackageVersion !== '${args.version}'`)
            .replaceAll(msgNeedle, `expected ${args.version} but got`),
        )
      }
      fs.writeFileSync(pkgJsonPath, `${JSON.stringify(pkg, null, 2)}\n`)

      const packOut = execFileSync(
        'npm',
        ['pack', '--ignore-scripts', '--json', '--pack-destination', outDir],
        { cwd: pkgDir, encoding: 'utf8' },
      )
      const packed = JSON.parse(packOut)
      if (!Array.isArray(packed) || packed.length !== 1 || typeof packed[0]?.filename !== 'string') {
        throw new Error(`Unexpected npm pack --json output for ${entry.name}: ${packOut}`)
      }
      const outFile = path.join(outDir, packed[0].filename)
      verifyRepackedTarball(outFile, spec, args.version)
      outPackages.push({
        name: entry.name,
        version: args.version,
        platformArchABI: entry.platformArchABI,
        filename: path.basename(outFile),
        sha256: sha256File(outFile),
        bytes: fs.statSync(outFile).size,
      })
      console.log(`relabeled ${entry.name} ${baseVersion} -> ${args.version} (${path.basename(outFile)})`)
    }

    fs.writeFileSync(
      path.join(outDir, 'manifest.json'),
      `${JSON.stringify({ schema: 1, version: args.version, packages: outPackages }, null, 2)}\n`,
    )
  } finally {
    fs.rmSync(stageRoot, { recursive: true, force: true })
  }
}

main()
