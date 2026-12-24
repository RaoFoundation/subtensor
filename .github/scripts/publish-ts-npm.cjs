#!/usr/bin/env node
'use strict'

/** Thin npm OIDC Trusted Publishing driver for `@bittensor/sdk` + platform packages. */

const path = require('node:path')
const { spawnSync } = require('node:child_process')
const { parseArgs } = require('node:util')
const {
  COMMIT_RE, SHA256_RE, createIsolatedNpmContext, isSemverGte, isStrictSemver,
  resolveTargets, sha256File, validatePublishArgs, verifyManifestAndTarballs,
} = require('./ts-dist-lib.cjs')

const DEFAULT_REGISTRY = 'https://registry.npmjs.org'

function parseIntOption(raw, name, min) {
  if (typeof raw !== 'string' || !/^\d+$/.test(raw)) throw new Error(`Invalid --${name}: ${JSON.stringify(raw)} (expected integer >= ${min})`)
  const n = Number(raw)
  if (!Number.isSafeInteger(n) || n < min) throw new Error(`Invalid --${name}: ${raw} (expected integer >= ${min})`)
  return n
}

function parseDeadlineOption(raw) {
  if (raw == null) return null
  if (typeof raw !== 'string' || !/^\d+(?:\.\d+)?$/.test(raw)) throw new Error(`Invalid --deadline: ${JSON.stringify(raw)}`)
  const n = Number(raw)
  if (!Number.isFinite(n) || n <= 0) throw new Error(`Invalid --deadline: ${raw}`)
  return n
}

function remainingTimeoutMs(deadline, capMs) {
  if (deadline == null) return capMs
  const remMs = Math.floor(deadline * 1000 - Date.now())
  if (remMs <= 0) throw new Error('Job deadline reached before npm publish completed')
  return Math.min(capMs, remMs)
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
      'repository-id': { type: 'string' }, environment: { type: 'string' },
      'allowed-workflow': { type: 'string', multiple: true },
      'npm-bin': { type: 'string', default: 'npm' }, 'python-bin': { type: 'string', default: 'python3' },
      'conflict-retries': { type: 'string', default: '6' }, 'conflict-retry-ms': { type: 'string', default: '5000' },
      deadline: { type: 'string' },
      'dry-run': { type: 'boolean', default: false }, 'allow-old-npm': { type: 'boolean', default: false },
    },
  })
  const expectedVersion = values['expected-version']
  if (!values['dist-dir'] || !expectedVersion) throw new Error('Usage: publish-ts-npm.cjs --dist-dir DIR --expected-version VER [...]')
  // L5: propagate --python-bin to ts-dist-lib.cjs helpers before delegating validation.
  process.env.PYTHON_BIN = values['python-bin']
  // L3: delegate version, dist-tag, registry URL, environment default, and repository-id validation to check-ts-release.py.
  const validated = validatePublishArgs({
    version: expectedVersion,
    tag: values.tag ?? null,
    registry: values.registry,
    environment: values.environment ?? null,
    repositoryId: values['repository-id'] ?? null,
  })
  if (values['expected-manifest-sha256'] != null && !SHA256_RE.test(values['expected-manifest-sha256'])) throw new Error('Invalid --expected-manifest-sha256')
  if (values['expected-source-commit'] != null && !COMMIT_RE.test(values['expected-source-commit'])) throw new Error('Invalid --expected-source-commit')
  const expectedCommits = values['expected-commit'] ?? []
  for (const c of expectedCommits) if (!COMMIT_RE.test(c)) throw new Error(`Invalid --expected-commit: ${c}`)
  return {
    distDir: path.resolve(values['dist-dir']), expectedVersion,
    isPrerelease: validated.isPrerelease,
    expectedManifestSha256: values['expected-manifest-sha256'] ?? null,
    expectedSourceCommit: values['expected-source-commit'] ?? null,
    expectedCommits, expectedRef: values['expected-ref'], packageJson: values['package-json'] ?? null,
    tag: validated.tag, registry: validated.registry, repository: values.repository,
    repositoryId: values['repository-id'] ?? null,
    environment: validated.environment,
    allowedWorkflows: values['allowed-workflow'] ?? [], npmBin: values['npm-bin'], pythonBin: values['python-bin'],
    conflictRetries: parseIntOption(values['conflict-retries'], 'conflict-retries', 1),
    conflictRetryMs: parseIntOption(values['conflict-retry-ms'], 'conflict-retry-ms', 0),
    deadline: parseDeadlineOption(values.deadline),
    dryRun: values['dry-run'], allowOldNpm: values['allow-old-npm'],
  }
}

function checkNpmVersion(args, ctx) {
  const res = spawnSync(args.npmBin, ['--version'], {
    cwd: ctx.workDir, env: ctx.env, encoding: 'utf8', timeout: remainingTimeoutMs(args.deadline, 30_000),
  })
  if (res.error) throw res.error
  if (res.status !== 0) throw new Error(`npm --version failed (${res.status}): ${(res.stderr || res.stdout || '').trim()}`)
  const versionText = (res.stdout ?? '').trim()
  if (!isStrictSemver(versionText)) throw new Error(`Could not parse npm version as SemVer 2.0.0: ${versionText}`)
  console.log(`npm CLI version: ${versionText}`)
  if (!isSemverGte(versionText, '11.5.1') && !args.allowOldNpm) {
    throw new Error(`npm >= 11.5.1 is required for npm Trusted Publishing (OIDC); found ${versionText}`)
  }
}

function runPreflight(args, { onlyPackage = null, expectPublished = false } = {}) {
  const res = spawnSync(args.pythonBin, [
    path.join(__dirname, 'check-ts-release.py'), '--version', args.expectedVersion,
    '--registry', args.registry, '--repository', args.repository, '--environment', args.environment,
    '--expected-ref', args.expectedRef, '--tag', args.tag,
    '--preflight-manifest', path.join(args.distDir, 'manifest.json'),
    '--wait-attempts', String(args.conflictRetries),
    '--wait-interval-seconds', String(args.conflictRetryMs / 1000),
    ...(args.repositoryId ? ['--repository-id', args.repositoryId] : []),
    ...(args.packageJson ? ['--package-json', args.packageJson] : []),
    ...(args.verifiedManifestSha256 ? ['--verified-manifest-sha256', args.verifiedManifestSha256] : []),
    ...(onlyPackage ? ['--package', onlyPackage] : []),
    ...(expectPublished ? ['--expect-published'] : []),
    ...(args.deadline != null ? ['--deadline', String(args.deadline)] : []),
    ...args.allowedWorkflows.flatMap((w) => ['--workflow', w]),
    ...(args.isPrerelease ? ['--allow-prerelease'] : []),
    ...args.expectedCommits.flatMap((c) => ['--expected-commit', c]),
  ], { encoding: 'utf8', timeout: remainingTimeoutMs(args.deadline, 300_000) })
  if (res.error) throw res.error
  if (res.status !== 0) throw new Error(`Preflight failed before npm upload: ${(res.stderr || res.stdout || '').trim()}`)
  const plan = JSON.parse(res.stdout)
  if (!Array.isArray(plan.publish) || !Array.isArray(plan.skip)) throw new Error(`Unexpected preflight output: ${res.stdout}`)
  return plan
}

const isPublishConflict = (stdout, stderr) => /EPUBLISHCONFLICT|cannot publish over the previously published versions|You cannot publish over/i.test(`${stdout}\n${stderr}`)

async function main() {
  const args = parseCli(process.argv.slice(2))
  const ctx = createIsolatedNpmContext(args.registry)
  try {
    checkNpmVersion(args, ctx)
    const manifest = verifyManifestAndTarballs(args.distDir, {
      expectedVersion: args.expectedVersion, expectedManifestSha256: args.expectedManifestSha256,
      expectedSourceCommit: args.expectedSourceCommit, expectLicense: true, targets: resolveTargets(args.packageJson),
    })
    args.verifiedManifestSha256 = sha256File(path.join(args.distDir, 'manifest.json'))
    const plan = runPreflight(args), byName = new Map(manifest.packages.map((p) => [p.name, p]))
    for (const skipped of plan.skip) console.log(`skipping ${skipped}@${args.expectedVersion}: already published with matching SHA-512 integrity and provenance`)
    for (let i = 0; i < plan.publish.length; i += 1) {
      const pkgName = plan.publish[i]
      if (i > 0 && runPreflight(args, { onlyPackage: pkgName }).skip.includes(pkgName)) {
        console.log(`skipping ${pkgName}@${args.expectedVersion}: published concurrently with matching integrity`)
        continue
      }
      const entry = byName.get(pkgName), spec = `${entry.name}@${entry.version}`
      console.log(`publishing ${spec} (${entry.filename}) via npm OIDC Trusted Publishing (--tag ${args.tag})`)
      const pub = spawnSync(args.npmBin, [
        'publish', path.join(args.distDir, entry.filename), '--access', 'public', '--provenance',
        '--tag', args.tag, '--registry', args.registry, ...(args.dryRun ? ['--dry-run'] : []),
      ], { cwd: ctx.workDir, env: ctx.env, encoding: 'utf8', timeout: remainingTimeoutMs(args.deadline, 180_000) })
      if (pub.stdout) process.stdout.write(pub.stdout)
      if (pub.stderr) process.stderr.write(pub.stderr)
      if (pub.error) throw pub.error
      if (pub.status !== 0) {
        if (!args.dryRun && isPublishConflict(pub.stdout ?? '', pub.stderr ?? '')) {
          console.warn(`npm publish reported conflict for ${spec}; verifying remote integrity and provenance`)
          const recovered = runPreflight(args, { onlyPackage: entry.name, expectPublished: true })
          if (recovered.skip.includes(entry.name)) {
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
