#!/usr/bin/env node
'use strict'

/**
 * Relabel a verified stable `@bittensor/sdk` tarball set (5 tarballs + manifest)
 * to a prerelease RC version (e.g. `0.1.0-rc.123`) without rebuilding Rust/WASM.
 */

const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { execFileSync } = require('node:child_process')
const {
  EXPECTED_PACKAGES,
  PLATFORM_NAMES,
  PRERELEASE_RE,
  SHA256_RE,
  STABLE_SEMVER_RE,
  cleanOutDir,
  packDirectory,
  rewriteNativeLoaderVersion,
  sha256File,
  verifyManifestAndTarballs,
  verifyTarball,
} = require('./ts-dist-lib.cjs')

function parseArgs(argv) {
  const args = { inDir: null, outDir: null, version: null, expectedManifestSha256: null }
  for (let i = 0; i < argv.length; i += 1) {
    switch (argv[i]) {
      case '--in-dir': args.inDir = argv[++i]; break
      case '--out-dir': args.outDir = argv[++i]; break
      case '--version': args.version = argv[++i]; break
      case '--expected-manifest-sha256': args.expectedManifestSha256 = argv[++i]; break
      default: throw new Error(`Unknown argument: ${argv[i]}`)
    }
  }
  if (!args.inDir || !args.outDir || !args.version) {
    throw new Error(
      'Usage: relabel-ts-dist.cjs --in-dir DIR --out-dir DIR --version X.Y.Z-rc.N [--expected-manifest-sha256 HEX]',
    )
  }
  if (!PRERELEASE_RE.test(args.version)) {
    throw new Error(`RC version must be a valid SemVer 2.0.0 prerelease (got ${args.version})`)
  }
  if (args.expectedManifestSha256 != null && !SHA256_RE.test(args.expectedManifestSha256)) {
    throw new Error(`Invalid --expected-manifest-sha256: ${args.expectedManifestSha256}`)
  }
  return args
}

function main() {
  const args = parseArgs(process.argv.slice(2))
  const inDir = path.resolve(args.inDir)
  const outDir = path.resolve(args.outDir)

  const inputManifest = verifyManifestAndTarballs(inDir, {
    expectedManifestSha256: args.expectedManifestSha256,
    expectLicense: true,
  })
  const baseVersion = inputManifest.version
  if (!STABLE_SEMVER_RE.test(baseVersion)) {
    throw new Error(`Input manifest version must be stable SemVer X.Y.Z (got ${baseVersion})`)
  }
  if (!args.version.startsWith(`${baseVersion}-`)) {
    throw new Error(`RC version ${args.version} does not match stable base version ${baseVersion}`)
  }

  cleanOutDir(outDir)
  const stageRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-relabel-'))
  try {
    const outPackages = []
    for (let i = 0; i < inputManifest.packages.length; i += 1) {
      const entry = inputManifest.packages[i]
      const spec = EXPECTED_PACKAGES[i]
      const srcTarball = path.join(inDir, entry.filename)
      const pkgStage = path.join(stageRoot, entry.platformArchABI ?? 'root')
      fs.mkdirSync(pkgStage, { recursive: true })
      execFileSync('tar', ['-xzf', srcTarball, '-C', pkgStage])
      const pkgDir = path.join(pkgStage, 'package')
      const pkgJsonPath = path.join(pkgDir, 'package.json')
      const pkg = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8'))
      pkg.version = args.version
      if (entry.name === '@bittensor/sdk') {
        for (const dep of PLATFORM_NAMES) pkg.optionalDependencies[dep] = args.version
        rewriteNativeLoaderVersion(path.join(pkgDir, 'native.cjs'), baseVersion, args.version)
      }
      fs.writeFileSync(pkgJsonPath, `${JSON.stringify(pkg, null, 2)}\n`)

      const outFile = packDirectory(pkgDir, outDir)
      verifyTarball(outFile, spec, args.version, {
        expectLicense: true,
        checkMainFiles: spec.name === '@bittensor/sdk',
      })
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
    const outManifest = {
      schema: 1,
      version: args.version,
      ...(inputManifest.sourceCommit ? { sourceCommit: inputManifest.sourceCommit } : {}),
      ...(inputManifest.workflowCommit ? { workflowCommit: inputManifest.workflowCommit } : {}),
      packages: outPackages,
    }
    fs.writeFileSync(path.join(outDir, 'manifest.json'), `${JSON.stringify(outManifest, null, 2)}\n`)
  } finally {
    fs.rmSync(stageRoot, { recursive: true, force: true })
  }
}

main()
