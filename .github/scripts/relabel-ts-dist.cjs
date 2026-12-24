#!/usr/bin/env node
'use strict'

/**
 * Relabel a verified stable `@bittensor/sdk` tarball set to a prerelease RC
 * version (e.g. `0.1.0-rc.123`) without rebuilding Rust/WASM.
 */

const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { parseArgs } = require('node:util')
const {
  SHA256_RE,
  commitStagedFiles,
  extractSafeTarball,
  hardenNativeLoader,
  isPrereleaseSemver,
  isStableSemver,
  packAndRecord,
  packageSpecsFor,
  resolveTargets,
  verifyManifestAndTarballs,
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
      'package-json': { type: 'string' },
    },
  })
  if (!values['in-dir'] || !values['out-dir'] || !values.version) {
    throw new Error('Usage: relabel-ts-dist.cjs --in-dir DIR --out-dir DIR --version X.Y.Z-rc.N [--expected-manifest-sha256 HEX] [--package-json PATH]')
  }
  if (!isPrereleaseSemver(values.version)) {
    throw new Error(`RC version must be a valid SemVer 2.0.0 prerelease (got ${values.version})`)
  }
  if (values['expected-manifest-sha256'] != null && !SHA256_RE.test(values['expected-manifest-sha256'])) {
    throw new Error(`Invalid --expected-manifest-sha256: ${values['expected-manifest-sha256']}`)
  }

  const targets = resolveTargets(values['package-json'] ?? null)
  const inDir = path.resolve(values['in-dir'])
  const outDir = path.resolve(values['out-dir'])
  fs.mkdirSync(outDir, { recursive: true })
  if (fs.existsSync(inDir) && fs.realpathSync(inDir) === fs.realpathSync(outDir)) {
    throw new Error(`--in-dir and --out-dir must be distinct directories (${inDir})`)
  }
  const inputManifest = verifyManifestAndTarballs(inDir, {
    expectedManifestSha256: values['expected-manifest-sha256'],
    expectLicense: true,
    packageJson: values['package-json'] ?? null,
    targets,
  })
  const baseVersion = inputManifest.version
  if (!isStableSemver(baseVersion)) {
    throw new Error(`Input manifest version must be stable SemVer X.Y.Z (got ${baseVersion})`)
  }
  if (!values.version.startsWith(`${baseVersion}-`)) {
    throw new Error(`RC version ${values.version} does not match stable base version ${baseVersion}`)
  }

  // L11: preserve canonical target ordering across RC relabeling.
  const specs = packageSpecsFor(targets)
  const entryByName = new Map(inputManifest.packages.map((e) => [e.name, e]))
  const stageRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-relabel-'))
  const stageOutDir = path.join(stageRoot, 'out')
  fs.mkdirSync(stageOutDir, { recursive: true })
  try {
    const outPackages = []
    for (const spec of specs) {
      const entry = entryByName.get(spec.name)
      if (!entry) throw new Error(`Input manifest missing package ${spec.name}`)
      const pkgStage = path.join(stageRoot, entry.platformArchABI ?? 'root')
      extractSafeTarball(path.join(inDir, entry.filename), pkgStage)
      const pkgDir = path.join(pkgStage, 'package')
      const pkgJsonPath = path.join(pkgDir, 'package.json')
      const pkg = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8'))
      pkg.version = values.version
      if (entry.name === '@bittensor/sdk') {
        for (const t of targets) pkg.optionalDependencies[t.name] = values.version
        hardenNativeLoader(path.join(pkgDir, 'native.cjs'), baseVersion, values.version, targets)
      }
      fs.writeFileSync(pkgJsonPath, `${JSON.stringify(pkg, null, 2)}\n`)
      const rec = packAndRecord(pkgDir, stageOutDir, spec, values.version, {
        expectLicense: true,
        expectedSourceCommit: inputManifest.sourceCommit ?? null,
        targets,
      })
      outPackages.push(rec)
      console.log(`relabeled ${entry.name} ${baseVersion} -> ${values.version} (${rec.filename})`)
    }
    writeManifest(stageOutDir, {
      version: values.version,
      sourceCommit: inputManifest.sourceCommit,
      workflowCommit: inputManifest.workflowCommit,
      packages: outPackages,
    })
    commitStagedFiles(stageOutDir, outDir, outPackages.map((e) => e.filename), targets)
  } finally {
    fs.rmSync(stageRoot, { recursive: true, force: true })
  }
}

main()
