#!/usr/bin/env node
'use strict'

/** Guard against direct `npm pack` or `npm publish` from `sdk/bittensor-ts/` (L26). */

const fs = require('node:fs')
const path = require('node:path')
const { assertOptionalDependencies, resolveTargets } = require('../../../.github/scripts/ts-dist-lib.cjs')

const pkgPath = path.resolve(process.cwd(), 'package.json')
const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8'))
try {
  // L3: delegate all target-catalog validation (unknown, duplicate, and missing triples)
  // to ts-dist-lib.cjs's resolveTargets() without duplicating ts-targets.json reads.
  const targets = resolveTargets(pkgPath)
  assertOptionalDependencies(pkg, targets, pkg.version, pkgPath)
} catch (err) {
  console.error(
    `Refusing direct npm pack/publish from sdk/bittensor-ts/ (${err.message}): *.node binaries are excluded from the main package and shipped via exact-version platform optionalDependencies. Stage and pack tarballs via .github/scripts/prepare-ts-dist.cjs instead.`,
  )
  process.exit(1)
}
