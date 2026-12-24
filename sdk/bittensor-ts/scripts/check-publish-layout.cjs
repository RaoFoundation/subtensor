#!/usr/bin/env node
'use strict'

/**
 * Guard against direct `npm pack` or `npm publish` from `sdk/bittensor-ts/`.
 * Platform native `.node` binaries are excluded from the main tarball and
 * shipped via exact-version `optionalDependencies` staged by
 * `.github/scripts/prepare-ts-dist.cjs`.
 */

const fs = require('node:fs')
const path = require('node:path')

const TRIPLE_TO_PACKAGE = {
  'x86_64-unknown-linux-gnu': '@bittensor/sdk-linux-x64-gnu',
  'aarch64-unknown-linux-gnu': '@bittensor/sdk-linux-arm64-gnu',
  'aarch64-apple-darwin': '@bittensor/sdk-darwin-arm64',
  'x86_64-apple-darwin': '@bittensor/sdk-darwin-x64',
}

const pkg = JSON.parse(fs.readFileSync(path.resolve(process.cwd(), 'package.json'), 'utf8'))
const required = (pkg.napi?.targets ?? []).map((t) => TRIPLE_TO_PACKAGE[t]).filter(Boolean)
if (
  required.length === 0 ||
  !pkg.optionalDependencies ||
  !required.every((name) => pkg.optionalDependencies[name] === pkg.version)
) {
  console.error(
    'Refusing direct npm pack/publish from sdk/bittensor-ts/: *.node binaries are excluded from the main package and shipped via exact-version platform optionalDependencies. Stage and pack tarballs via .github/scripts/prepare-ts-dist.cjs instead.',
  )
  process.exit(1)
}
