#!/usr/bin/env node
'use strict'

/**
 * Thin npm OIDC Trusted Publishing driver for `@bittensor/sdk` and its 4
 * platform native packages.
 *
 * Delegates all registry / dist-tag / integrity / SLSA provenance / DSSE
 * verification to `check-ts-release.py` (single source of truth), preflights
 * ALL 5 packages BEFORE uploading the first tarball, runs every `npm` command
 * from an isolated empty temp `cwd` with distinct `user.npmrc` and
 * `global.npmrc` files, scrubs ambient auth/config/OIDC tokens, and retries
 * `EPUBLISHCONFLICT` races with bounded backoff.
 */

const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { spawnSync } = require('node:child_process')
const {
  COMMIT_RE,
  SEMVER_RE,
  SHA256_RE,
  verifyManifestAndTarballs,
} = require('./ts-dist-lib.cjs')

const DEFAULT_REGISTRY = 'https://registry.npmjs.org'
const TAG_RE = /^[A-Za-z0-9._-]+$/
const SCRUB_ENV_RE = /^(npm_token|node_auth_token|npm_config_|npm_id_token|sigstore_id_token)/i

function parseArgs(argv) {
  const args = {
    distDir: null,
    expectedVersion: null,
    expectedManifestSha256: null,
    expectedSourceCommit: null,
    expectedCommits: [],
    expectedRef: 'refs/heads/main',
    tag: null,
    registry: DEFAULT_REGISTRY,
    repository: 'RaoFoundation/subtensor',
    environment: null,
    allowedWorkflows: [],
    npmBin: 'npm',
    pythonBin: 'python3',
    conflictRetries: 6,
    conflictRetryMs: 5000,
    dryRun: false,
    allowOldNpm: false,
  }
  for (let i = 0; i < argv.length; i += 1) {
    switch (argv[i]) {
      case '--dist-dir': args.distDir = argv[++i]; break
      case '--expected-version': args.expectedVersion = argv[++i]; break
      case '--expected-manifest-sha256': args.expectedManifestSha256 = argv[++i]; break
      case '--expected-source-commit': args.expectedSourceCommit = argv[++i]; break
      case '--expected-commit': args.expectedCommits.push(argv[++i]); break
      case '--expected-ref': args.expectedRef = argv[++i]; break
      case '--tag': args.tag = argv[++i]; break
      case '--registry': args.registry = argv[++i]; break
      case '--repository': args.repository = argv[++i]; break
      case '--environment': args.environment = argv[++i]; break
      case '--allowed-workflow': args.allowedWorkflows.push(argv[++i]); break
      case '--npm-bin': args.npmBin = argv[++i]; break
      case '--python-bin': args.pythonBin = argv[++i]; break
      case '--conflict-retries': args.conflictRetries = Number(argv[++i]); break
      case '--conflict-retry-ms': args.conflictRetryMs = Number(argv[++i]); break
      case '--dry-run': args.dryRun = true; break
      case '--allow-old-npm': args.allowOldNpm = true; break
      default: throw new Error(`Unknown argument: ${argv[i]}`)
    }
  }
  if (!args.distDir || !args.expectedVersion) {
    throw new Error(
      'Usage: publish-ts-npm.cjs --dist-dir DIR --expected-version VER [--expected-manifest-sha256 HEX] [--tag TAG] [--environment ENV] [--repository OWNER/REPO] [--dry-run]',
    )
  }
  if (!SEMVER_RE.test(args.expectedVersion)) {
    throw new Error(`--expected-version must be valid SemVer 2.0.0 (got ${args.expectedVersion})`)
  }
  const isPrerelease = args.expectedVersion.includes('-')
  if (isPrerelease) {
    if (!args.tag || !TAG_RE.test(args.tag) || args.tag === 'latest') {
      throw new Error(`Prerelease ${args.expectedVersion} requires a non-"latest" --tag`)
    }
  } else {
    args.tag = args.tag ?? 'latest'
    if (!TAG_RE.test(args.tag)) throw new Error(`Invalid --tag: ${args.tag}`)
  }
  if (args.expectedManifestSha256 != null && !SHA256_RE.test(args.expectedManifestSha256)) {
    throw new Error(`Invalid --expected-manifest-sha256: ${args.expectedManifestSha256}`)
  }
  if (args.expectedSourceCommit != null && !COMMIT_RE.test(args.expectedSourceCommit)) {
    throw new Error(`Invalid --expected-source-commit: ${args.expectedSourceCommit}`)
  }
  for (const commit of args.expectedCommits) {
    if (!COMMIT_RE.test(commit)) throw new Error(`Invalid --expected-commit: ${commit}`)
  }
  const parsedReg = new URL(args.registry)
  const isLoopback =
    parsedReg.protocol === 'http:' &&
    (parsedReg.hostname === '127.0.0.1' || parsedReg.hostname === 'localhost')
  if (parsedReg.protocol !== 'https:' && !isLoopback) {
    throw new Error(`Refusing non-HTTPS npm registry: ${args.registry}`)
  }
  args.registry = args.registry.replace(/\/+$/, '')
  args.environment = args.environment ?? (isPrerelease ? 'testnet' : 'mainnet')
  return args
}

function createIsolatedNpmContext(registry) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'bittensor-ts-npm-'))
  const workDir = path.join(root, 'cwd')
  fs.mkdirSync(workDir, { recursive: true })
  const userConfig = path.join(root, 'user.npmrc')
  const globalConfig = path.join(root, 'global.npmrc')
  // Pin both default and scoped @bittensor registry inside controlled user.npmrc,
  // keeping user.npmrc and global.npmrc distinct (npm aborts if both point to /dev/null).
  fs.writeFileSync(userConfig, `registry=${registry}/\n@bittensor:registry=${registry}/\n`, { mode: 0o600 })
  fs.writeFileSync(globalConfig, '', { mode: 0o600 })

  const env = { ...process.env }
  for (const key of Object.keys(env)) {
    if (SCRUB_ENV_RE.test(key)) delete env[key]
  }
  env.NPM_CONFIG_REGISTRY = registry
  env.NPM_CONFIG_USERCONFIG = userConfig
  env.NPM_CONFIG_GLOBALCONFIG = globalConfig
  return { root, workDir, userConfig, globalConfig, env }
}

function checkNpmVersion(npmBin, ctx, allowOldNpm) {
  const res = spawnSync(npmBin, ['--version'], { cwd: ctx.workDir, env: ctx.env, encoding: 'utf8' })
  if (res.error) throw res.error
  if (res.status !== 0) {
    throw new Error(`npm --version failed (${res.status}): ${(res.stderr || res.stdout || '').trim()}`)
  }
  const versionText = (res.stdout ?? '').trim()
  const match = /^(\d+)\.(\d+)\.(\d+)/.exec(versionText)
  if (!match) throw new Error(`Could not parse npm version: ${versionText}`)
  const [maj, min, pat] = match.slice(1).map(Number)
  console.log(`npm CLI version: ${versionText}`)
  const ok = maj > 11 || (maj === 11 && (min > 5 || (min === 5 && pat >= 1)))
  if (!ok && !allowOldNpm) {
    throw new Error(`npm >= 11.5.1 is required for npm Trusted Publishing (OIDC); found ${versionText}`)
  }
}

function runCheckScript(args, extraArgs) {
  const scriptPath = path.join(__dirname, 'check-ts-release.py')
  const cmdArgs = [
    scriptPath,
    '--version', args.expectedVersion,
    '--registry', args.registry,
    '--repository', args.repository,
    '--environment', args.environment,
    '--expected-ref', args.expectedRef,
    '--tag', args.tag,
    ...args.allowedWorkflows.flatMap((w) => ['--workflow', w]),
    ...(args.expectedVersion.includes('-') ? ['--allow-prerelease'] : []),
    ...args.expectedCommits.flatMap((c) => ['--expected-commit', c]),
    ...extraArgs,
  ]
  const res = spawnSync(args.pythonBin, cmdArgs, { encoding: 'utf8' })
  if (res.error) throw res.error
  return res
}

function preflightAllPackages(args, distDir) {
  const res = runCheckScript(args, ['--preflight-manifest', path.join(distDir, 'manifest.json')])
  if (res.status !== 0) {
    const detail = (res.stderr || res.stdout || '').trim()
    throw new Error(
      `Preflight failed before any npm upload (npm versions are immutable; bump sdk/bittensor-ts/package.json if a prior partial publish had different bytes): ${detail}`,
    )
  }
  const plan = JSON.parse(res.stdout)
  if (!Array.isArray(plan.publish) || !Array.isArray(plan.skip)) {
    throw new Error(`Unexpected preflight output: ${res.stdout}`)
  }
  return plan
}

function isPublishConflict(stdout, stderr) {
  return /EPUBLISHCONFLICT|cannot publish over the previously published versions|You cannot publish over/i.test(
    `${stdout}\n${stderr}`,
  )
}

async function verifyConflictWithBackoff(args, distDir, pkgName) {
  for (let attempt = 1; attempt <= args.conflictRetries; attempt += 1) {
    const res = runCheckScript(args, [
      '--preflight-manifest', path.join(distDir, 'manifest.json'),
      '--package', pkgName,
      '--allow-pending-attestation',
    ])
    if (res.status === 0) {
      const plan = JSON.parse(res.stdout)
      if (plan.skip.includes(pkgName)) return true
      // Version or attestation not yet visible after conflict; wait and retry.
    } else if (res.status === 1) {
      // Hard integrity / provenance / deprecation mismatch — fail immediately.
      throw new Error((res.stderr || res.stdout || '').trim())
    }
    if (attempt < args.conflictRetries) {
      await new Promise((r) => setTimeout(r, args.conflictRetryMs))
    }
  }
  return false
}

async function main() {
  const args = parseArgs(process.argv.slice(2))
  const distDir = path.resolve(args.distDir)
  const ctx = createIsolatedNpmContext(args.registry)
  try {
    checkNpmVersion(args.npmBin, ctx, args.allowOldNpm)
    const manifest = verifyManifestAndTarballs(distDir, {
      expectedVersion: args.expectedVersion,
      expectedManifestSha256: args.expectedManifestSha256,
      expectedSourceCommit: args.expectedSourceCommit,
      expectLicense: true,
    })

    // Preflight ALL 5 packages before uploading the first tarball (no partial publishes).
    const plan = preflightAllPackages(args, distDir)
    const byName = new Map(manifest.packages.map((p) => [p.name, p]))
    for (const skipped of plan.skip) {
      console.log(`skipping ${skipped}@${args.expectedVersion}: already published with matching SHA-512 integrity and provenance`)
    }

    for (const pkgName of plan.publish) {
      const entry = byName.get(pkgName)
      const spec = `${entry.name}@${entry.version}`
      const tarballPath = path.join(distDir, entry.filename)
      const publishArgs = [
        'publish',
        tarballPath,
        '--access', 'public',
        '--provenance',
        '--tag', args.tag,
        '--registry', args.registry,
        ...(args.dryRun ? ['--dry-run'] : []),
      ]
      console.log(`publishing ${spec} (${entry.filename}) via npm OIDC Trusted Publishing (--tag ${args.tag})`)
      const pub = spawnSync(args.npmBin, publishArgs, {
        cwd: ctx.workDir,
        env: ctx.env,
        encoding: 'utf8',
      })
      if (pub.stdout) process.stdout.write(pub.stdout)
      if (pub.stderr) process.stderr.write(pub.stderr)
      if (pub.error) throw pub.error
      if (pub.status !== 0) {
        if (!args.dryRun && isPublishConflict(pub.stdout ?? '', pub.stderr ?? '')) {
          console.warn(`npm publish reported conflict for ${spec}; verifying remote integrity and provenance`)
          if (await verifyConflictWithBackoff(args, distDir, entry.name)) {
            console.log(`skipping ${spec}: concurrently published version matches local integrity and provenance`)
            continue
          }
        }
        throw new Error(`npm publish failed for ${spec} (exit ${pub.status})`)
      }
    }
  } finally {
    fs.rmSync(ctx.root, { recursive: true, force: true })
  }
}

main().catch((err) => {
  console.error(err instanceof Error ? err.message : err)
  process.exitCode = 1
})
