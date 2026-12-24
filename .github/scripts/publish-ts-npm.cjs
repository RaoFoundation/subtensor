#!/usr/bin/env node
'use strict'

/**
 * Publish verified `@bittensor/sdk` tarballs to npm via OIDC Trusted Publishing.
 *
 * Security and idempotency invariants:
 *   - Requires npm >= 11.5.1 (minimum CLI version for npm Trusted Publishing).
 *   - Verifies manifest.json order (4 platform packages first, `@bittensor/sdk`
 *     last), exact expected version, SHA-256 of every tarball, and tarball
 *     metadata (no `private: true`, `publishConfig.access === "public"`, zero
 *     `*.node` binaries inside `@bittensor/sdk`).
 *   - Checks `npm view <pkg>@<version> --json` before each publish, handling
 *     404 cleanly and skipping an already-published package only when its
 *     registry SLSA provenance verifies via `check-ts-release.py` for our
 *     repository, allowed workflows, and environment (failing closed on
 *     missing or invalid provenance, including on publish conflict races).
 *   - Runs `npm publish <tarball> --access public --provenance` with NO
 *     `NPM_TOKEN` or `NODE_AUTH_TOKEN` in the child environment.
 */

const crypto = require('node:crypto')
const fs = require('node:fs')
const path = require('node:path')
const { execFileSync, spawnSync } = require('node:child_process')

const COMMIT_SHA_RE = /^[0-9a-fA-F]{40}$/

const EXPECTED_ORDER = [
  '@bittensor/sdk-linux-x64-gnu',
  '@bittensor/sdk-linux-arm64-gnu',
  '@bittensor/sdk-darwin-arm64',
  '@bittensor/sdk-darwin-x64',
  '@bittensor/sdk',
]

function parseArgs(argv) {
  const args = {
    distDir: null,
    expectedVersion: null,
    expectedCommit: null,
    tag: null,
    npmBin: 'npm',
    environment: 'mainnet',
    checkBin: null,
    conflictRetryDelayMs: 2000,
    dryRun: false,
    allowOldNpm: false,
  }
  for (let i = 0; i < argv.length; i += 1) {
    switch (argv[i]) {
      case '--dist-dir':
        args.distDir = argv[++i]
        break
      case '--expected-version':
        args.expectedVersion = argv[++i]
        break
      case '--expected-commit':
        args.expectedCommit = argv[++i]
        break
      case '--conflict-retry-delay-ms':
        args.conflictRetryDelayMs = Number(argv[++i])
        break
      case '--tag':
        args.tag = argv[++i]
        break
      case '--npm-bin':
        args.npmBin = argv[++i]
        break
      case '--environment':
        args.environment = argv[++i]
        break
      case '--check-bin':
        args.checkBin = argv[++i]
        break
      case '--dry-run':
        args.dryRun = true
        break
      case '--allow-old-npm':
        args.allowOldNpm = true
        break
      default:
        throw new Error(`Unknown argument: ${argv[i]}`)
    }
  }
  if (!args.distDir || !args.expectedVersion) {
    throw new Error(
      'Usage: publish-ts-npm.cjs --dist-dir DIR --expected-version VER [--expected-commit SHA] [--tag TAG] [--environment ENV] [--dry-run]',
    )
  }
  if (args.expectedCommit !== null) {
    if (!COMMIT_SHA_RE.test(args.expectedCommit)) {
      throw new Error(`Invalid --expected-commit SHA (expected 40-hex): ${args.expectedCommit}`)
    }
    args.expectedCommit = args.expectedCommit.toLowerCase()
  }
  if (!Number.isFinite(args.conflictRetryDelayMs) || args.conflictRetryDelayMs < 0) {
    throw new Error(`Invalid --conflict-retry-delay-ms: ${args.conflictRetryDelayMs}`)
  }
  return args
}

function cleanNpmEnv() {
  const env = {}
  for (const [key, value] of Object.entries(process.env)) {
    if (/^(?:npm_token|node_auth_token|npm_config_.*_?authtoken)$/i.test(key)) {
      continue
    }
    env[key] = value
  }
  return env
}

function cleanCheckEnv(baseEnv) {
  const env = {}
  for (const [key, value] of Object.entries(baseEnv)) {
    if (/^(?:actions_id_token_request_(?:url|token)|npm_token|node_auth_token|npm_config_.*_?authtoken|github_token|gh_token)$/i.test(key)) {
      continue
    }
    env[key] = value
  }
  return env
}

function sleepSync(ms) {
  if (ms <= 0) return
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms)
}

function checkNpmVersion(npmBin, env, allowOldNpm) {
  const versionText = execFileSync(npmBin, ['--version'], { env, encoding: 'utf8' }).trim()
  const match = /^(\d+)\.(\d+)\.(\d+)/.exec(versionText)
  if (!match) {
    throw new Error(`Could not parse npm version: ${versionText}`)
  }
  const [maj, min, pat] = match.slice(1).map(Number)
  console.log(`npm CLI version: ${versionText}`)
  const ok = maj > 11 || (maj === 11 && (min > 5 || (min === 5 && pat >= 1)))
  if (!ok && !allowOldNpm) {
    throw new Error(
      `npm >= 11.5.1 is required for npm Trusted Publishing (OIDC); found ${versionText}`,
    )
  }
}

function sha256File(filePath) {
  const hash = crypto.createHash('sha256')
  hash.update(fs.readFileSync(filePath))
  return hash.digest('hex')
}

function verifyDist(distDir, expectedVersion, expectedCommit) {
  const manifestPath = path.join(distDir, 'manifest.json')
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'))
  if (manifest.schema !== 1 || manifest.version !== expectedVersion) {
    throw new Error(
      `manifest.json version mismatch: expected ${expectedVersion}, got ${manifest.version}`,
    )
  }
  const manifestCommit = manifest.commit ? String(manifest.commit).toLowerCase() : null
  if (manifestCommit !== null && !COMMIT_SHA_RE.test(manifestCommit)) {
    throw new Error(`Invalid commit in manifest.json: ${manifest.commit}`)
  }
  if (expectedCommit !== null && manifestCommit !== null && manifestCommit !== expectedCommit) {
    throw new Error(
      `manifest.json commit mismatch: expected ${expectedCommit}, got ${manifestCommit}`,
    )
  }
  const resolvedCommit = expectedCommit ?? manifestCommit
  if (!Array.isArray(manifest.packages)) {
    throw new Error('manifest.json is missing packages array')
  }
  const names = manifest.packages.map((p) => p.name)
  if (JSON.stringify(names) !== JSON.stringify(EXPECTED_ORDER)) {
    throw new Error(
      `manifest.json package order must publish platform packages before @bittensor/sdk; got ${JSON.stringify(names)}`,
    )
  }

  for (const entry of manifest.packages) {
    if (entry.version !== expectedVersion) {
      throw new Error(`manifest entry ${entry.name} version ${entry.version} != ${expectedVersion}`)
    }
    const tarballPath = path.join(distDir, entry.filename)
    if (path.dirname(tarballPath) !== distDir) {
      throw new Error(`Invalid filename in manifest: ${entry.filename}`)
    }
    const actualSha = sha256File(tarballPath)
    if (actualSha !== entry.sha256) {
      throw new Error(`Checksum mismatch for ${entry.filename}: ${actualSha} != ${entry.sha256}`)
    }

    const entries = execFileSync('tar', ['-tzf', tarballPath], { encoding: 'utf8' })
      .split('\n')
      .map((l) => l.trim())
      .filter(Boolean)
    const pkg = JSON.parse(
      execFileSync('tar', ['-xOzf', tarballPath, 'package/package.json'], { encoding: 'utf8' }),
    )
    if (pkg.name !== entry.name || pkg.version !== expectedVersion) {
      throw new Error(
        `Tarball ${entry.filename} metadata ${pkg.name}@${pkg.version} != ${entry.name}@${expectedVersion}`,
      )
    }
    if (pkg.private || pkg.publishConfig?.access !== 'public') {
      throw new Error(`Tarball ${entry.filename} is not configured for public publish`)
    }
    if (resolvedCommit !== null && String(pkg.gitHead ?? '').toLowerCase() !== resolvedCommit) {
      throw new Error(
        `Tarball ${entry.filename} gitHead (${pkg.gitHead}) does not match expected commit ${resolvedCommit}`,
      )
    }
    if (entry.name === '@bittensor/sdk') {
      const strayNode = entries.filter((e) => e.endsWith('.node'))
      if (strayNode.length > 0) {
        throw new Error(`Refusing to publish @bittensor/sdk containing .node files: ${strayNode.join(', ')}`)
      }
      for (const platPkg of EXPECTED_ORDER.slice(0, 4)) {
        if (pkg.optionalDependencies?.[platPkg] !== expectedVersion) {
          throw new Error(
            `@bittensor/sdk optionalDependencies[${platPkg}] must equal ${expectedVersion}`,
          )
        }
      }
    }
  }
  return { packages: manifest.packages, commit: resolvedCommit }
}

const PUBLISH_CONFLICT_RE =
  /\bEPUBLISHCONFLICT\b|cannot publish over (?:existing|the previously published) versions?/i

function isNotFoundView(stdout, stderr) {
  try {
    const parsed = JSON.parse(stdout)
    if (parsed?.error?.code === 'E404') return true
  } catch {
    // Fall through to text matching for non-JSON npm errors.
  }
  return /\bE404\b|HTTP 404|\b404 Not Found\b|not in this registry|No match found/i.test(
    `${stdout}\n${stderr}`,
  )
}

function verifyPublishedProvenance(args, env, name, version, expectedCommit) {
  const checkArgs = ['--version', version, '--package', name, '--environment', args.environment]
  if (version.includes('-')) checkArgs.push('--allow-prerelease')
  if (expectedCommit) checkArgs.push('--expected-commit', expectedCommit)
  if (env.npm_config_registry) checkArgs.push('--registry', env.npm_config_registry)
  const bin = args.checkBin || 'uv'
  const argv = args.checkBin
    ? checkArgs
    : ['run', '--quiet', '--locked', '--script', path.join(__dirname, 'check-ts-release.py'), ...checkArgs]
  const result = spawnSync(bin, argv, { env: cleanCheckEnv(env), encoding: 'utf8' })
  if (result.error) throw result.error
  if (result.status !== 0) {
    const detail = (result.stderr || result.stdout || '').trim()
    throw new Error(
      `${name}@${version} is already published on npm but failed provenance verification: ${detail}`,
    )
  }
}

function isAlreadyPublished(args, env, name, version, expectedCommit) {
  const spec = `${name}@${version}`
  const result = spawnSync(args.npmBin, ['view', spec, '--json'], {
    env,
    encoding: 'utf8',
  })
  if (result.error) {
    throw result.error
  }
  const stdout = (result.stdout ?? '').trim()
  const stderr = (result.stderr ?? '').trim()
  if (result.status !== 0) {
    if (isNotFoundView(stdout, stderr)) {
      return false
    }
    throw new Error(
      `npm view ${spec} --json failed with status ${result.status}: ${stderr || stdout}`,
    )
  }
  if (!stdout) {
    // Missing version on an existing package can return exit 0 with empty stdout.
    return false
  }
  let meta
  try {
    meta = JSON.parse(stdout)
  } catch (error) {
    throw new Error(
      `npm view ${spec} --json returned non-JSON output while checking published package: ${error.message}`,
    )
  }
  if (!meta || typeof meta !== 'object' || Array.isArray(meta)) {
    throw new Error(
      `npm view ${spec} --json returned unexpected metadata; refusing to skip ${spec}`,
    )
  }
  if (meta.name !== name || meta.version !== version) {
    throw new Error(
      `npm view ${spec} --json returned unexpected package metadata (${meta.name}@${meta.version}); refusing to skip`,
    )
  }
  if (expectedCommit && String(meta.gitHead ?? '').toLowerCase() !== expectedCommit) {
    throw new Error(
      `${spec} is already published on npm from commit ${meta.gitHead ?? 'unknown'}, which does not match expected commit ${expectedCommit}`,
    )
  }
  verifyPublishedProvenance(args, env, name, version, expectedCommit)
  return true
}

function main() {
  const args = parseArgs(process.argv.slice(2))
  const distDir = path.resolve(args.distDir)
  if (args.expectedVersion.includes('-') && (!args.tag || args.tag === 'latest')) {
    throw new Error(
      `Refusing to publish prerelease version ${args.expectedVersion} without an explicit non-latest --tag`,
    )
  }
  const env = cleanNpmEnv()

  checkNpmVersion(args.npmBin, env, args.allowOldNpm)
  const { packages, commit } = verifyDist(distDir, args.expectedVersion, args.expectedCommit)

  for (const entry of packages) {
    const spec = `${entry.name}@${entry.version}`
    const tarballPath = path.join(distDir, entry.filename)
    if (isAlreadyPublished(args, env, entry.name, entry.version, commit)) {
      console.log(`skipping ${spec}: already published on npm with verified provenance`)
      continue
    }
    const publishArgs = ['publish', tarballPath, '--access', 'public', '--provenance']
    if (args.tag) {
      publishArgs.push('--tag', args.tag)
    }
    if (args.dryRun) {
      publishArgs.push('--dry-run')
    }
    console.log(`publishing ${spec} (${entry.filename}) via npm OIDC Trusted Publishing`)
    const pub = spawnSync(args.npmBin, publishArgs, { env, encoding: 'utf8' })
    if (pub.stdout) process.stdout.write(pub.stdout)
    if (pub.stderr) process.stderr.write(pub.stderr)
    if (pub.error) {
      throw pub.error
    }
    if (pub.status === 0) {
      continue
    }
    if (!args.dryRun && PUBLISH_CONFLICT_RE.test(`${pub.stdout ?? ''}\n${pub.stderr ?? ''}`)) {
      const maxAttempts = 4
      let recovered = false
      let lastErr = null
      for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
        try {
          if (isAlreadyPublished(args, env, entry.name, entry.version, commit)) {
            recovered = true
            break
          }
        } catch (err) {
          lastErr = err
        }
        if (attempt < maxAttempts) {
          sleepSync(args.conflictRetryDelayMs * attempt)
        }
      }
      if (recovered) {
        console.log(`skipping ${spec}: published concurrently with verified provenance`)
        continue
      }
      const detail = lastErr ? `: ${lastErr.message}` : ''
      throw new Error(
        `npm publish reported existing version for ${spec}, but registry did not expose verified provenance${detail}`,
      )
    }
    throw new Error(`npm publish failed for ${spec} with status ${pub.status}`)
  }
}

main()
