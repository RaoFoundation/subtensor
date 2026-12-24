#!/usr/bin/env node
'use strict'

/** Thin npm OIDC Trusted Publishing driver for `@bittensor/sdk` + platform packages. */

const path = require('node:path')
const { spawnSync } = require('node:child_process')
const { parseArgs } = require('node:util')
const {
  COMMIT_RE, SHA256_RE, createIsolatedNpmContext, isPrereleaseSemver,
  isSemverGte, isStrictSemver, resolveTargets, sha256File, verifyManifestAndTarballs,
} = require('./ts-dist-lib.cjs')

const DEFAULT_REGISTRY = 'https://registry.npmjs.org'
const TAG_RE = /^[A-Za-z0-9._-]+$/
// L8: npm refuses dist-tags that parse as valid SemVer versions or major/minor ranges (e.g. `v1.4`, `1.2.3`).
const SEMVER_LIKE_TAG_RE = /^v?\d+(?:\.\d+){0,2}(?:[-+].*)?$/i

function parseIntOption(raw, name, min) {
  if (typeof raw !== 'string' || !/^\d+$/.test(raw)) throw new Error(`Invalid --${name}: ${JSON.stringify(raw)} (expected integer >= ${min})`)
  const n = Number(raw)
  if (!Number.isSafeInteger(n) || n < min) throw new Error(`Invalid --${name}: ${raw} (expected integer >= ${min})`)
  return n
}

function parseCli(argv) {
  const { values } = parseArgs({
    args: argv, strict: true, allowPositionals: false,
    options: {
      'dist-dir': { type: 'string' }, 'expected-version': { type: 'string' },
      'expected-manifest-sha256': { type: 'string' }, 'expected-source-commit': { type: 'string' },
      'expected-commit': { type: 'string', multiple: true }, 'expected-ref': { type: 'string', default: 'refs/heads/main' },
      'package-json': { type: 'string' }, tag: { type: 'string' },
      registry: { type: 'string', default: DEFAULT_REGISTRY }, repository: { type: 'string', default: 'RaoFoundation/subtensor' },
      environment: { type: 'string' }, 'allowed-workflow': { type: 'string', multiple: true },
      'npm-bin': { type: 'string', default: 'npm' }, 'python-bin': { type: 'string', default: 'python3' },
      'conflict-retries': { type: 'string', default: '6' }, 'conflict-retry-ms': { type: 'string', default: '5000' },
      'dry-run': { type: 'boolean', default: false }, 'allow-old-npm': { type: 'boolean', default: false },
    },
  })
  const expectedVersion = values['expected-version']
  if (!values['dist-dir'] || !expectedVersion) throw new Error('Usage: publish-ts-npm.cjs --dist-dir DIR --expected-version VER [...]')
  if (!isStrictSemver(expectedVersion)) throw new Error(`--expected-version must be valid SemVer 2.0.0 (got ${expectedVersion})`)
  const isPrerelease = isPrereleaseSemver(expectedVersion)
  const tag = isPrerelease ? values.tag : (values.tag ?? 'latest')
  if (!tag || !TAG_RE.test(tag) || SEMVER_LIKE_TAG_RE.test(tag) || (isPrerelease && tag === 'latest')) {
    throw new Error(`Invalid or disallowed --tag ${JSON.stringify(tag)} for ${expectedVersion}`)
  }
  if (values['expected-manifest-sha256'] != null && !SHA256_RE.test(values['expected-manifest-sha256'])) throw new Error('Invalid --expected-manifest-sha256')
  if (values['expected-source-commit'] != null && !COMMIT_RE.test(values['expected-source-commit'])) throw new Error('Invalid --expected-source-commit')
  const expectedCommits = values['expected-commit'] ?? []
  for (const c of expectedCommits) if (!COMMIT_RE.test(c)) throw new Error(`Invalid --expected-commit: ${c}`)
  const parsedReg = new URL(values.registry)
  if (parsedReg.protocol !== 'https:' && !(parsedReg.protocol === 'http:' && (parsedReg.hostname === '127.0.0.1' || parsedReg.hostname === 'localhost'))) {
    throw new Error(`Refusing non-HTTPS npm registry: ${values.registry}`)
  }
  return {
    distDir: path.resolve(values['dist-dir']), expectedVersion,
    expectedManifestSha256: values['expected-manifest-sha256'] ?? null,
    expectedSourceCommit: values['expected-source-commit'] ?? null,
    expectedCommits, expectedRef: values['expected-ref'], packageJson: values['package-json'] ?? null,
    tag, registry: values.registry.replace(/\/+$/, ''), repository: values.repository,
    environment: values.environment ?? (isPrerelease ? 'testnet' : 'mainnet'),
    allowedWorkflows: values['allowed-workflow'] ?? [], npmBin: values['npm-bin'], pythonBin: values['python-bin'],
    conflictRetries: parseIntOption(values['conflict-retries'], 'conflict-retries', 1),
    conflictRetryMs: parseIntOption(values['conflict-retry-ms'], 'conflict-retry-ms', 0),
    dryRun: values['dry-run'], allowOldNpm: values['allow-old-npm'],
  }
}

function checkNpmVersion(npmBin, ctx, allowOldNpm) {
  const res = spawnSync(npmBin, ['--version'], { cwd: ctx.workDir, env: ctx.env, encoding: 'utf8' })
  if (res.error) throw res.error
  if (res.status !== 0) throw new Error(`npm --version failed (${res.status}): ${(res.stderr || res.stdout || '').trim()}`)
  const versionText = (res.stdout ?? '').trim()
  if (!isStrictSemver(versionText)) throw new Error(`Could not parse npm version as SemVer 2.0.0: ${versionText}`)
  console.log(`npm CLI version: ${versionText}`)
  if (!isSemverGte(versionText, '11.5.1') && !allowOldNpm) {
    throw new Error(`npm >= 11.5.1 is required for npm Trusted Publishing (OIDC); found ${versionText}`)
  }
}

function runCheckScript(args, extraArgs) {
  const res = spawnSync(args.pythonBin, [
    path.join(__dirname, 'check-ts-release.py'), '--version', args.expectedVersion,
    '--registry', args.registry, '--repository', args.repository, '--environment', args.environment,
    '--expected-ref', args.expectedRef, '--tag', args.tag,
    ...(args.packageJson ? ['--package-json', args.packageJson] : []),
    ...(args.verifiedManifestSha256 ? ['--verified-manifest-sha256', args.verifiedManifestSha256] : []),
    ...args.allowedWorkflows.flatMap((w) => ['--workflow', w]),
    ...(isPrereleaseSemver(args.expectedVersion) ? ['--allow-prerelease'] : []),
    ...args.expectedCommits.flatMap((c) => ['--expected-commit', c]),
    ...extraArgs,
  ], { encoding: 'utf8' })
  if (res.error) throw res.error
  return res
}

async function preflightPackages(args, onlyPackage = null) {
  const attempts = args.conflictRetries
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    // M6: disable --allow-pending on the final attempt so permanent dist-tag mismatch surfaces `npm dist-tag add ...`.
    const extra = [
      '--preflight-manifest', path.join(args.distDir, 'manifest.json'),
      ...(attempt < attempts ? ['--allow-pending'] : []),
      ...(onlyPackage ? ['--package', onlyPackage] : []),
    ]
    const res = runCheckScript(args, extra)
    if (res.status !== 0) throw new Error(`Preflight failed before npm upload: ${(res.stderr || res.stdout || '').trim()}`)
    const plan = JSON.parse(res.stdout)
    if (!Array.isArray(plan.publish) || !Array.isArray(plan.skip)) throw new Error(`Unexpected preflight output: ${res.stdout}`)
    const pending = Array.isArray(plan.pending) ? plan.pending : []
    if (pending.length === 0) return plan
    console.warn(`npm publication metadata/attestations still pending for ${pending.join(', ')} (attempt ${attempt}/${attempts}); waiting...`)
    await new Promise((r) => setTimeout(r, args.conflictRetryMs))
  }
  throw new Error('Preflight failed before npm upload: exhausted pending retry attempts')
}

const isPublishConflict = (stdout, stderr) => /EPUBLISHCONFLICT|cannot publish over the previously published versions|You cannot publish over/i.test(`${stdout}\n${stderr}`)

async function verifyConflictWithBackoff(args, pkgName) {
  for (let attempt = 1; attempt <= args.conflictRetries; attempt += 1) {
    const extra = [
      '--preflight-manifest', path.join(args.distDir, 'manifest.json'),
      '--package', pkgName,
      ...(attempt < args.conflictRetries ? ['--allow-pending'] : []),
    ]
    const res = runCheckScript(args, extra)
    if (res.status === 0) { if (JSON.parse(res.stdout).skip.includes(pkgName)) return true }
    else if (res.status === 1) throw new Error((res.stderr || res.stdout || '').trim())
    if (attempt < args.conflictRetries) await new Promise((r) => setTimeout(r, args.conflictRetryMs))
  }
  return false
}

async function main() {
  const args = parseCli(process.argv.slice(2))
  const ctx = createIsolatedNpmContext(args.registry)
  try {
    checkNpmVersion(args.npmBin, ctx, args.allowOldNpm)
    const manifest = verifyManifestAndTarballs(args.distDir, {
      expectedVersion: args.expectedVersion, expectedManifestSha256: args.expectedManifestSha256,
      expectedSourceCommit: args.expectedSourceCommit, expectLicense: true, targets: resolveTargets(args.packageJson),
    })
    args.verifiedManifestSha256 = sha256File(path.join(args.distDir, 'manifest.json'))
    const plan = await preflightPackages(args), byName = new Map(manifest.packages.map((p) => [p.name, p]))
    for (const skipped of plan.skip) console.log(`skipping ${skipped}@${args.expectedVersion}: already published with matching SHA-512 integrity and provenance`)
    for (let i = 0; i < plan.publish.length; i += 1) {
      const pkgName = plan.publish[i]
      if (i > 0 && (await preflightPackages(args, pkgName)).skip.includes(pkgName)) {
        console.log(`skipping ${pkgName}@${args.expectedVersion}: published concurrently with matching integrity`)
        continue
      }
      const entry = byName.get(pkgName), spec = `${entry.name}@${entry.version}`
      console.log(`publishing ${spec} (${entry.filename}) via npm OIDC Trusted Publishing (--tag ${args.tag})`)
      const pub = spawnSync(args.npmBin, [
        'publish', path.join(args.distDir, entry.filename), '--access', 'public', '--provenance',
        '--tag', args.tag, '--registry', args.registry, ...(args.dryRun ? ['--dry-run'] : []),
      ], { cwd: ctx.workDir, env: ctx.env, encoding: 'utf8' })
      if (pub.stdout) process.stdout.write(pub.stdout)
      if (pub.stderr) process.stderr.write(pub.stderr)
      if (pub.error) throw pub.error
      if (pub.status !== 0) {
        if (!args.dryRun && isPublishConflict(pub.stdout ?? '', pub.stderr ?? '')) {
          console.warn(`npm publish reported conflict for ${spec}; verifying remote integrity and provenance`)
          if (await verifyConflictWithBackoff(args, entry.name)) {
            console.log(`skipping ${spec}: concurrently published version matches local integrity and provenance`)
            continue
          }
        }
        throw new Error(`npm publish failed for ${spec} (exit ${pub.status})`)
      }
    }
  } finally { ctx.cleanup() }
}

main().catch((err) => { console.error(err instanceof Error ? err.message : err); process.exitCode = 1 })
