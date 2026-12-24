#!/usr/bin/env node
'use strict'

/**
 * Guard against direct `npm pack` or `npm publish` from `sdk/bittensor-ts/`.
 * Platform `.node` binaries are excluded from the main tarball and shipped via
 * exact-version `optionalDependencies` staged by `.github/scripts/prepare-ts-dist.cjs`.
 */

const fs = require('node:fs')
const path = require('node:path')

const catalogPath = path.resolve(__dirname, '../../../.github/scripts/ts-targets.json')
if (!fs.existsSync(catalogPath)) {
  console.error(`Missing shared target catalog: ${catalogPath}`)
  process.exit(1)
}
const byTriple = Object.fromEntries(
  JSON.parse(fs.readFileSync(catalogPath, 'utf8')).targets.map((t) => [t.triple, t.name]),
)
const pkg = JSON.parse(fs.readFileSync(path.resolve(process.cwd(), 'package.json'), 'utf8'))
const targets = pkg.napi?.targets
if (!Array.isArray(targets) || targets.length === 0) {
  console.error('package.json is missing napi.targets')
  process.exit(1)
}
const required = targets.map((triple) => {
  if (!byTriple[triple]) {
    console.error(`Unknown napi target triple in package.json: ${triple}`)
    process.exit(1)
  }
  return byTriple[triple]
})
if (!pkg.optionalDependencies || !required.every((name) => pkg.optionalDependencies[name] === pkg.version)) {
  console.error(
    'Refusing direct npm pack/publish from sdk/bittensor-ts/: *.node binaries are excluded from the main package and shipped via exact-version platform optionalDependencies. Stage and pack tarballs via .github/scripts/prepare-ts-dist.cjs instead.',
  )
  process.exit(1)
}
