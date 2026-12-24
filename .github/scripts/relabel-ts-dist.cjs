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

const PRERELEASE_RE = /^[0-9]+\.[0-9]+\.[0-9]+-[0-9A-Za-z.-]+$/
const COMMIT_SHA_RE = /^[0-9a-fA-F]{40}$/
const EXPECTED_ORDER = [
  '@bittensor/sdk-linux-x64-gnu',
  '@bittensor/sdk-linux-arm64-gnu',
  '@bittensor/sdk-darwin-arm64',
  '@bittensor/sdk-darwin-x64',
  '@bittensor/sdk',
]

function parseArgs(argv) {
  const args = { inDir: null, outDir: null, version: null }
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
      default:
        throw new Error(`Unknown argument: ${argv[i]}`)
    }
  }
  if (!args.inDir || !args.outDir || !args.version) {
    throw new Error('Usage: relabel-ts-dist.cjs --in-dir DIR --out-dir DIR --version X.Y.Z-rc.N')
  }
  return args
}

function sha256File(filePath) {
  const hash = crypto.createHash('sha256')
  hash.update(fs.readFileSync(filePath))
  return hash.digest('hex')
}

function main() {
  const args = parseArgs(process.argv.slice(2))
  if (!PRERELEASE_RE.test(args.version)) {
    throw new Error(`RC version must be a prerelease semver (got ${args.version})`)
  }

  const inDir = path.resolve(args.inDir)
  const outDir = path.resolve(args.outDir)
  const inputManifest = JSON.parse(fs.readFileSync(path.join(inDir, 'manifest.json'), 'utf8'))
  if (inputManifest.schema !== 1 || !Array.isArray(inputManifest.packages)) {
    throw new Error('Invalid input manifest.json')
  }
  const names = inputManifest.packages.map((p) => p.name)
  if (JSON.stringify(names) !== JSON.stringify(EXPECTED_ORDER)) {
    throw new Error(`Unexpected manifest package order: ${JSON.stringify(names)}`)
  }
  const commit = inputManifest.commit ?? null
  if (commit !== null && (typeof commit !== 'string' || !COMMIT_SHA_RE.test(commit))) {
    throw new Error(`Invalid commit in input manifest.json: ${commit}`)
  }
  const baseVersion = inputManifest.version
  if (!args.version.startsWith(`${baseVersion}-`)) {
    throw new Error(`RC version ${args.version} does not match stable base version ${baseVersion}`)
  }

  fs.mkdirSync(outDir, { recursive: true })
  const stageRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-relabel-'))
  try {
    const outPackages = []
    for (const entry of inputManifest.packages) {
      const srcTarball = path.join(inDir, entry.filename)
      const actualSha = sha256File(srcTarball)
      if (actualSha !== entry.sha256) {
        throw new Error(`Checksum mismatch for ${entry.filename}: ${actualSha} != ${entry.sha256}`)
      }
      const pkgStage = path.join(stageRoot, entry.platformArchABI ?? 'root')
      fs.mkdirSync(pkgStage, { recursive: true })
      execFileSync('tar', ['-xzf', srcTarball, '-C', pkgStage])
      const pkgDir = path.join(pkgStage, 'package')
      const pkgJsonPath = path.join(pkgDir, 'package.json')
      const pkg = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8'))
      if (pkg.name !== entry.name || pkg.version !== baseVersion) {
        throw new Error(`Unexpected package metadata in ${entry.filename}: ${pkg.name}@${pkg.version}`)
      }
      if (commit !== null && String(pkg.gitHead ?? '').toLowerCase() !== commit.toLowerCase()) {
        throw new Error(`Package ${entry.filename} gitHead (${pkg.gitHead}) != manifest commit (${commit})`)
      }
      pkg.version = args.version
      if (entry.name === '@bittensor/sdk') {
        if (!pkg.optionalDependencies || typeof pkg.optionalDependencies !== 'object') {
          throw new Error('Root package is missing optionalDependencies')
        }
        for (const depName of EXPECTED_ORDER.slice(0, 4)) {
          if (pkg.optionalDependencies[depName] !== baseVersion) {
            throw new Error(
              `Expected optionalDependencies[${depName}] === ${baseVersion}, got ${pkg.optionalDependencies[depName]}`,
            )
          }
          pkg.optionalDependencies[depName] = args.version
        }
        const loaderPath = path.join(pkgDir, 'native.cjs')
        const loader = fs.readFileSync(loaderPath, 'utf8')
        const checkToken = `bindingPackageVersion !== '${baseVersion}'`
        const msgToken = `expected ${baseVersion} but got`
        if (!loader.includes(checkToken) || !loader.includes(msgToken)) {
          throw new Error(`native.cjs did not contain expected version guard tokens for ${baseVersion}`)
        }
        fs.writeFileSync(
          loaderPath,
          loader
            .replaceAll(checkToken, `bindingPackageVersion !== '${args.version}'`)
            .replaceAll(msgToken, `expected ${args.version} but got`),
        )
      }
      fs.writeFileSync(pkgJsonPath, `${JSON.stringify(pkg, null, 2)}\n`)

      const packOut = execFileSync(
        'npm',
        ['pack', '--ignore-scripts', '--json', '--pack-destination', outDir],
        { cwd: pkgDir, encoding: 'utf8' },
      )
      const packed = JSON.parse(packOut)
      const outFile = path.join(outDir, packed[0].filename)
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
      `${JSON.stringify({ schema: 1, version: args.version, ...(commit ? { commit: commit.toLowerCase() } : {}), packages: outPackages }, null, 2)}\n`,
    )
  } finally {
    fs.rmSync(stageRoot, { recursive: true, force: true })
  }
}

main()
