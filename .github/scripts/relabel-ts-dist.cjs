#!/usr/bin/env node
'use strict'

/**
 * Relabel a verified stable `@bittensor/sdk` tarball set to a prerelease RC
 * version (e.g. `0.1.0-rc.123`) without rebuilding Rust/WASM.
 */

const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { execFileSync } = require('node:child_process')
const { parseArgs } = require('node:util')
const {
  EXPECTED_TARGETS,
  PRERELEASE_RE,
  SHA256_RE,
  STABLE_SEMVER_RE,
  cleanOutDir,
  hardenNativeLoader,
  packDirectory,
  packageSpecsFor,
  sha256File,
  verifyManifestAndTarballs,
  verifyTarball,
  writeManifest,
} = require('./ts-dist-lib.cjs')

function main() {
  const { values } = parseArgs({
    strict: true,
    allowPositionals: false,
    options: {
      'in-dir': { type: 'string' },
      'out-dir': { type: 'string' },
      version: { type: 'string' },
      'expected-manifest-sha256': { type: 'string' },
    },
  })
  if (!values['in-dir'] || !values['out-dir'] || !values.version) {
    throw new Error('Usage: relabel-ts-dist.cjs --in-dir DIR --out-dir DIR --version X.Y.Z-rc.N [--expected-manifest-sha256 HEX]')
  }
  if (!PRERELEASE_RE.test(values.version)) {
    throw new Error(`RC version must be a valid SemVer 2.0.0 prerelease (got ${values.version})`)
  }
  if (values['expected-manifest-sha256'] != null && !SHA256_RE.test(values['expected-manifest-sha256'])) {
    throw new Error(`Invalid --expected-manifest-sha256: ${values['expected-manifest-sha256']}`)
  }

  const inDir = path.resolve(values['in-dir'])
  const outDir = path.resolve(values['out-dir'])
  const inputManifest = verifyManifestAndTarballs(inDir, {
    expectedManifestSha256: values['expected-manifest-sha256'],
    expectLicense: true,
  })
  const baseVersion = inputManifest.version
  if (!STABLE_SEMVER_RE.test(baseVersion)) {
    throw new Error(`Input manifest version must be stable SemVer X.Y.Z (got ${baseVersion})`)
  }
  if (!values.version.startsWith(`${baseVersion}-`)) {
    throw new Error(`RC version ${values.version} does not match stable base version ${baseVersion}`)
  }

  const specs = packageSpecsFor(EXPECTED_TARGETS)
  cleanOutDir(outDir)
  const stageRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-relabel-'))
  try {
    const outPackages = []
    for (let i = 0; i < inputManifest.packages.length; i += 1) {
      const entry = inputManifest.packages[i]
      const spec = specs[i]
      const pkgStage = path.join(stageRoot, entry.platformArchABI ?? 'root')
      fs.mkdirSync(pkgStage, { recursive: true })
      execFileSync('tar', ['-xzf', path.join(inDir, entry.filename), '-C', pkgStage])
      const pkgDir = path.join(pkgStage, 'package')
      const pkgJsonPath = path.join(pkgDir, 'package.json')
      const pkg = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8'))
      pkg.version = values.version
      if (entry.name === '@bittensor/sdk') {
        for (const t of EXPECTED_TARGETS) pkg.optionalDependencies[t.name] = values.version
        hardenNativeLoader(path.join(pkgDir, 'native.cjs'), baseVersion, values.version)
      }
      fs.writeFileSync(pkgJsonPath, `${JSON.stringify(pkg, null, 2)}\n`)

      const outFile = packDirectory(pkgDir, outDir)
      verifyTarball(outFile, spec, values.version, { expectLicense: true, checkMainFiles: spec.name === '@bittensor/sdk' })
      outPackages.push({
        name: entry.name,
        version: values.version,
        platformArchABI: entry.platformArchABI,
        filename: path.basename(outFile),
        sha256: sha256File(outFile),
        bytes: fs.statSync(outFile).size,
      })
      console.log(`relabeled ${entry.name} ${baseVersion} -> ${values.version} (${path.basename(outFile)})`)
    }
    writeManifest(outDir, {
      version: values.version,
      sourceCommit: inputManifest.sourceCommit,
      workflowCommit: inputManifest.workflowCommit,
      packages: outPackages,
    })
  } finally {
    fs.rmSync(stageRoot, { recursive: true, force: true })
  }
}

main()
