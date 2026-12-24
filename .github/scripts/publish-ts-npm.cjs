#!/usr/bin/env node
'use strict'

/**
 * Thin npm OIDC Trusted Publishing driver for `@bittensor/sdk` and its
 * platform native packages.
 */

const path = require('node:path')
const { spawnSync } = require('node:child_process')
const { parseArgs } = require('node:util')
const {
  COMMIT_RE,
  SEMVER_RE,
  SHA256_RE,
  createIsolatedNpmContext,
  resolveTargets,
  verifyManifestAndTarballs,
} = require('./ts-dist-lib.cjs')

const DEFAULT_REGISTRY = 'https://registry.npmjs.org'
const TAG_RE = /^[A-Za-z0-9._-]+$/

function parseCli(argv) {
  const { values } = parseArgs({
    args: argv,
    strict: true,
    allowPositionals: false,
    options: {
      'dist-dir': { type: 'string' },
      'expected-version': { type: 'string' },
      'expected-manifest-sha256': { type: 'string' },
      'expected-source-commit': { type: 'string' },
      'expected-commit': { type: 'string', multiple: true },
      'expected-ref': { type: 'string', default: 'refs/heads/main' },
      'package-json': { type: 'string' },
      tag: { type: 'string' },
      registry: { type: 'string', default: DEFAULT_REGISTRY },
      repository: { type: 'string', default: 'RaoFoundation/subtensor' },
      environment: { type: 'string' },
      'allowed-workflow': { type: 'string', multiple: true },
      'npm-bin': { type: 'string', default: 'npm' },
      'python-bin': { type: 'string', default: 'python3' },
      'conflict-retries': { type: 'string', default: '6' },
      'conflict-retry-ms': { type: 'string', default: '5000' },
      'dry-run': { type: 'boolean', default: false },
      'allow-old-npm': { type: 'boolean', default: false },
    },
  })
  const expectedVersion = values['expected-version']
  if (!values['dist-dir'] || !expectedVersion) {
    throw new Error('Usage: publish-ts-npm.cjs --dist-dir DIR --expected-version VER [--expected-manifest-sha256 HEX] [--tag TAG] [--environment ENV]')
  }
  if (!SEMVER_RE.test(expectedVersion)) {
    throw new Error(`--expected-version must be valid SemVer 2.0.0 (got ${expectedVersion})`)
  }
  const isPrerelease = expectedVersion.includes('-')
  const tag = isPrerelease ? values.tag : (values.tag ?? 'latest')
  if (!tag || !TAG_RE.test(tag) || (isPrerelease && tag === 'latest')) {
    throw new Error(`Invalid or disallowed --tag ${JSON.stringify(tag)} for ${expectedVersion}`)
  }
  if (values['expected-manifest-sha256'] != null && !SHA256_RE.test(values['expected-manifest-sha256'])) {
    throw new Error(`Invalid --expected-manifest-sha256: ${values['expected-manifest-sha256']}`)
  }
  if (values['expected-source-commit'] != null && !COMMIT_RE.test(values['expected-source-commit'])) {
    throw new Error(`Invalid --expected-source-commit: ${values['expected-source-commit']}`)
  }
  const expectedCommits = values['expected-commit'] ?? []
  for (const commit of expectedCommits) {
    if (!COMMIT_RE.test(commit)) throw new Error(`Invalid --expected-commit: ${commit}`)
  }
  const parsedReg = new URL(values.registry)
  const isLoopback = parsedReg.protocol === 'http:' && (parsedReg.hostname === '127.0.0.1' || parsedReg.hostname === 'localhost')
  if (parsedReg.protocol !== 'https:' && !isLoopback) {
    throw new Error(`Refusing non-HTTPS npm registry: ${values.registry}`)
  }
  return {
    distDir: path.resolve(values['dist-dir']),
    expectedVersion,
    expectedManifestSha256: values['expected-manifest-sha256'] ?? null,
    expectedSourceCommit: values['expected-source-commit'] ?? null,
    expectedCommits,
    expectedRef: values['expected-ref'],
    packageJson: values['package-json'] ?? null,
    tag,
    registry: values.registry.replace(/\/+$/, ''),
    repository: values.repository,
    environment: values.environment ?? (isPrerelease ? 'testnet' : 'mainnet'),
    allowedWorkflows: values['allowed-workflow'] ?? [],
    npmBin: values['npm-bin'],
    pythonBin: values['python-bin'],
    conflictRetries: Number(values['conflict-retries']),
    conflictRetryMs: Number(values['conflict-retry-ms']),
    dryRun: values['dry-run'],
    allowOldNpm: values['allow-old-npm'],
  }
}

function checkNpmVersion(npmBin, ctx, allowOldNpm) {
  const res = spawnSync(npmBin, ['--version'], { cwd: ctx.workDir, env: ctx.env, encoding: 'utf8' })
  if (res.error) throw res.error
  if (res.status !== 0) throw new Error(`npm --version failed (${res.status}): ${(res.stderr || res.stdout || '').trim()}`)
  const versionText = (res.stdout ?? '').trim()
  const match = /^(\d+)\.(\d+)\.(\d+)/.exec(versionText)
  if (!match) throw new Error(`Could not parse npm version: ${versionText}`)
  const [maj, min, pat] = match.slice(1).map(Number)
  console.log(`npm CLI version: ${versionText}`)
  if (!(maj > 11 || (maj === 11 && (min > 5 || (min === 5 && pat >= 1)))) && !allowOldNpm) {
    throw new Error(`npm >= 11.5.1 is required for npm Trusted Publishing (OIDC); found ${versionText}`)
  }
}

function runCheckScript(args, extraArgs) {
  const cmdArgs = [
    path.join(__dirname, 'check-ts-release.py'),
    '--version', args.expectedVersion,
    '--registry', args.registry,
    '--repository', args.repository,
    '--environment', args.environment,
    '--expected-ref', args.expectedRef,
    '--tag', args.tag,
    ...(args.packageJson ? ['--package-json', args.packageJson] : []),
    ...args.allowedWorkflows.flatMap((w) => ['--workflow', w]),
    ...(args.expectedVersion.includes('-') ? ['--allow-prerelease'] : []),
    ...args.expectedCommits.flatMap((c) => ['--expected-commit', c]),
    ...extraArgs,
  ]
  const res = spawnSync(args.pythonBin, cmdArgs, { encoding: 'utf8' })
  if (res.error) throw res.error
  return res
}

function preflightPackages(args, onlyPackage = null) {
  const extra = ['--preflight-manifest', path.join(args.distDir, 'manifest.json')]
  if (onlyPackage) extra.push('--package', onlyPackage)
  const res = runCheckScript(args, extra)
  if (res.status !== 0) {
    const detail = (res.stderr || res.stdout || '').trim()
    throw new Error(`Preflight failed before npm upload: ${detail}`)
  }
  const plan = JSON.parse(res.stdout)
  if (!Array.isArray(plan.publish) || !Array.isArray(plan.skip)) {
    throw new Error(`Unexpected preflight output: ${res.stdout}`)
  }
  return plan
}

function isPublishConflict(stdout, stderr) {
  return /EPUBLISHCONFLICT|cannot publish over the previously published versions|You cannot publish over/i.test(`${stdout}\n${stderr}`)
}

async function verifyConflictWithBackoff(args, pkgName) {
  for (let attempt = 1; attempt <= args.conflictRetries; attempt += 1) {
    const res = runCheckScript(args, [
      '--preflight-manifest', path.join(args.distDir, 'manifest.json'),
      '--package', pkgName,
      '--allow-pending',
    ])
    if (res.status === 0) {
      const plan = JSON.parse(res.stdout)
      if (plan.skip.includes(pkgName)) return true
      // Version, attestation metadata, or dist-tag still propagating; retry.
    } else if (res.status === 1) {
      throw new Error((res.stderr || res.stdout || '').trim())
    }
    if (attempt < args.conflictRetries) {
      await new Promise((r) => setTimeout(r, args.conflictRetryMs))
    }
  }
  return false
}

async function main() {
  const args = parseCli(process.argv.slice(2))
  const targets = resolveTargets(args.packageJson)
  const ctx = createIsolatedNpmContext(args.registry)
  try {
    checkNpmVersion(args.npmBin, ctx, args.allowOldNpm)
    const manifest = verifyManifestAndTarballs(args.distDir, {
      expectedVersion: args.expectedVersion,
      expectedManifestSha256: args.expectedManifestSha256,
      expectedSourceCommit: args.expectedSourceCommit,
      expectLicense: true,
      targets,
    })

    const plan = preflightPackages(args)
    const byName = new Map(manifest.packages.map((p) => [p.name, p]))
    for (const skipped of plan.skip) {
      console.log(`skipping ${skipped}@${args.expectedVersion}: already published with matching SHA-512 integrity and provenance`)
    }

    for (const pkgName of plan.publish) {
      // Re-verify dist-tags immediately before publishing @bittensor/sdk to prevent tag races.
      if (pkgName === '@bittensor/sdk' && plan.publish.length > 1) {
        const recheck = preflightPackages(args, pkgName)
        if (recheck.skip.includes(pkgName)) {
          console.log(`skipping ${pkgName}@${args.expectedVersion}: published concurrently with matching integrity`)
          continue
        }
      }
      const entry = byName.get(pkgName)
      const spec = `${entry.name}@${entry.version}`
      const publishArgs = [
        'publish', path.join(args.distDir, entry.filename),
        '--access', 'public', '--provenance', '--tag', args.tag, '--registry', args.registry,
        ...(args.dryRun ? ['--dry-run'] : []),
      ]
      console.log(`publishing ${spec} (${entry.filename}) via npm OIDC Trusted Publishing (--tag ${args.tag})`)
      const pub = spawnSync(args.npmBin, publishArgs, { cwd: ctx.workDir, env: ctx.env, encoding: 'utf8' })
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
  } finally {
    ctx.cleanup()
  }
}

main().catch((err) => {
  console.error(err instanceof Error ? err.message : err)
  process.exitCode = 1
})
