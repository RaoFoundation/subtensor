#!/usr/bin/env node
'use strict'

/**
 * Publish verified `@bittensor/sdk` tarballs to npm via OIDC Trusted Publishing.
 *
 * Security and idempotency invariants:
 *   - Requires npm >= 11.5.1 (minimum CLI version for npm Trusted Publishing).
 *   - Enforces strict SemVer 2.0.0 and requires a non-`latest` `--tag` for
 *     prerelease versions, refusing to move a prerelease dist-tag backward.
 *   - Optionally verifies manifest.json SHA-256 against the upstream build job.
 *   - Verifies manifest.json order (4 platform packages first, `@bittensor/sdk`
 *     last), exact expected version, exact byte length and SHA-256 of every
 *     tarball, tarball metadata (no `private: true`, `publishConfig.access ===
 *     "public"`, repository URL, exact platform `os`/`cpu`/`libc` and `.node`
 *     entry, zero `.node`/`.map` files inside `@bittensor/sdk`), and no `.npmrc`
 *     in `distDir`.
 *   - Scrubs all `NPM_TOKEN`, `NODE_AUTH_TOKEN`, and `NPM_CONFIG_*` variables
 *     case-insensitively and pins `--registry`, `NPM_CONFIG_USERCONFIG=/dev/null`,
 *     and `NPM_CONFIG_GLOBALCONFIG=/dev/null`.
 *   - Checks `npm view <pkg>@<version> --json --registry <registry>` before each
 *     publish (and on `EPUBLISHCONFLICT` races). Only skips an already-published
 *     version when remote `dist.integrity` matches the local tarball's SHA-512
 *     SRI AND its npm SLSA provenance attestation matches repository, allowed
 *     workflow, and environment; fails closed on any mismatch.
 *   - Runs `npm publish <tarball> --access public --provenance --registry <registry>`.
 */

const crypto = require('node:crypto')
const fs = require('node:fs')
const path = require('node:path')
const { execFileSync, spawnSync } = require('node:child_process')

const PRERELEASE_ID = '(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)'
const NUMERIC_ID_RE = /^(?:0|[1-9][0-9]*)$/
const SEMVER_RE = new RegExp(
  `^(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)(?:-(${PRERELEASE_ID}(?:\\.${PRERELEASE_ID})*))?$`,
)
const TAG_RE = /^[A-Za-z0-9._-]+$/
const SHA256_RE = /^[0-9a-f]{64}$/i
const DEFAULT_REGISTRY = 'https://registry.npmjs.org'
const EXPECTED_REPOSITORY_URL = 'git+https://github.com/RaoFoundation/subtensor.git'

const STABLE_PUBLISHER_WORKFLOWS = [
  'release-train.yml',
  'watch-mainnet-release.yml',
  'publish-ts-stable.yml',
]
const RC_PUBLISHER_WORKFLOWS = ['release-train.yml']

const STATEMENT_TYPE = 'https://in-toto.io/Statement/v1'
const SLSA_PROVENANCE_PREDICATE = 'https://slsa.dev/provenance/v1'
const GITHUB_WORKFLOW_BUILD_TYPE =
  'https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1'
const GITHUB_HOSTED_BUILDER_ID = 'https://github.com/actions/runner/github-hosted'
const GITHUB_OIDC_ISSUER = 'https://token.actions.githubusercontent.com'

const FULCIO_OID_ISSUER_V1 = '1.3.6.1.4.1.57264.1.1'
const FULCIO_OID_GITHUB_REPO = '1.3.6.1.4.1.57264.1.5'
const FULCIO_OID_ISSUER_V2 = '1.3.6.1.4.1.57264.1.8'
const FULCIO_OID_BUILD_SIGNER_URI = '1.3.6.1.4.1.57264.1.9'
const FULCIO_OID_RUNNER_ENVIRONMENT = '1.3.6.1.4.1.57264.1.11'
const FULCIO_OID_SOURCE_REPO_URI = '1.3.6.1.4.1.57264.1.12'
const FULCIO_OID_DEPLOYMENT_ENV = '1.3.6.1.4.1.57264.1.23'
const FULCIO_OID_OIDC_SUB = '1.3.6.1.4.1.57264.1.24'

const EXPECTED_PACKAGES = [
  {
    name: '@bittensor/sdk-linux-x64-gnu',
    platformArchABI: 'linux-x64-gnu',
    os: ['linux'],
    cpu: ['x64'],
    libc: ['glibc'],
  },
  {
    name: '@bittensor/sdk-linux-arm64-gnu',
    platformArchABI: 'linux-arm64-gnu',
    os: ['linux'],
    cpu: ['arm64'],
    libc: ['glibc'],
  },
  {
    name: '@bittensor/sdk-darwin-arm64',
    platformArchABI: 'darwin-arm64',
    os: ['darwin'],
    cpu: ['arm64'],
    libc: undefined,
  },
  {
    name: '@bittensor/sdk-darwin-x64',
    platformArchABI: 'darwin-x64',
    os: ['darwin'],
    cpu: ['x64'],
    libc: undefined,
  },
  {
    name: '@bittensor/sdk',
    platformArchABI: null,
    os: undefined,
    cpu: undefined,
    libc: undefined,
  },
]
const EXPECTED_ORDER = EXPECTED_PACKAGES.map((p) => p.name)
const PLATFORM_NAMES = EXPECTED_ORDER.slice(0, 4)

function parseArgs(argv) {
  const args = {
    distDir: null,
    expectedVersion: null,
    expectedManifestSha256: null,
    tag: null,
    registry: DEFAULT_REGISTRY,
    repository: 'RaoFoundation/subtensor',
    environment: null,
    allowedWorkflows: [],
    npmBin: 'npm',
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
      case '--expected-manifest-sha256':
        args.expectedManifestSha256 = argv[++i]
        break
      case '--tag':
        args.tag = argv[++i]
        break
      case '--registry':
        args.registry = argv[++i]
        break
      case '--repository':
        args.repository = argv[++i]
        break
      case '--environment':
        args.environment = argv[++i]
        break
      case '--allowed-workflow':
        args.allowedWorkflows.push(argv[++i])
        break
      case '--npm-bin':
        args.npmBin = argv[++i]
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
      'Usage: publish-ts-npm.cjs --dist-dir DIR --expected-version VER [--expected-manifest-sha256 HEX] [--tag TAG] [--environment ENV] [--repository OWNER/REPO] [--dry-run]',
    )
  }
  if (!SEMVER_RE.test(args.expectedVersion)) {
    throw new Error(`--expected-version must be valid SemVer 2.0.0 (got ${args.expectedVersion})`)
  }
  if (args.expectedVersion.includes('-')) {
    if (!args.tag || !TAG_RE.test(args.tag) || args.tag === 'latest') {
      throw new Error(
        `Prerelease version ${args.expectedVersion} requires a non-"latest" --tag matching /^[A-Za-z0-9._-]+$/`,
      )
    }
  } else if (args.tag != null && !TAG_RE.test(args.tag)) {
    throw new Error(`Invalid --tag value: ${args.tag}`)
  }
  if (args.expectedManifestSha256 != null && !SHA256_RE.test(args.expectedManifestSha256)) {
    throw new Error(`Invalid --expected-manifest-sha256 value: ${args.expectedManifestSha256}`)
  }

  let registryUrl
  try {
    registryUrl = new URL(args.registry)
  } catch {
    throw new Error(`Invalid --registry URL: ${args.registry}`)
  }
  const isLoopbackHttp =
    registryUrl.protocol === 'http:' &&
    (registryUrl.hostname === '127.0.0.1' || registryUrl.hostname === 'localhost')
  if (registryUrl.protocol !== 'https:' && !isLoopbackHttp) {
    throw new Error(`Refusing non-HTTPS npm registry: ${args.registry}`)
  }
  args.registry = args.registry.replace(/\/+$/, '')

  if (!args.environment) {
    args.environment = args.expectedVersion.includes('-') ? 'testnet' : 'mainnet'
  }
  if (args.allowedWorkflows.length === 0) {
    args.allowedWorkflows =
      args.environment === 'testnet' ? RC_PUBLISHER_WORKFLOWS : STABLE_PUBLISHER_WORKFLOWS
  }
  return args
}

function compareSemver(a, b) {
  const ma = SEMVER_RE.exec(a)
  const mb = SEMVER_RE.exec(b)
  if (!ma || !mb) {
    throw new Error(`Cannot compare non-SemVer versions: ${a} vs ${b}`)
  }
  for (let i = 1; i <= 3; i += 1) {
    const diff = Number(ma[i]) - Number(mb[i])
    if (diff !== 0) return diff
  }
  const preA = ma[4]
  const preB = mb[4]
  if (!preA && !preB) return 0
  if (!preA) return 1
  if (!preB) return -1
  const idsA = preA.split('.')
  const idsB = preB.split('.')
  const len = Math.min(idsA.length, idsB.length)
  for (let i = 0; i < len; i += 1) {
    const ia = idsA[i]
    const ib = idsB[i]
    if (ia === ib) continue
    const numA = NUMERIC_ID_RE.test(ia)
    const numB = NUMERIC_ID_RE.test(ib)
    if (numA && numB) {
      const ba = BigInt(ia)
      const bb = BigInt(ib)
      return ba < bb ? -1 : 1
    }
    if (numA) return -1
    if (numB) return 1
    return ia < ib ? -1 : 1
  }
  return idsA.length - idsB.length
}

function cleanNpmEnv(registry) {
  const env = { ...process.env }
  for (const key of Object.keys(env)) {
    if (/^(npm_token|node_auth_token|npm_config_)/i.test(key)) {
      delete env[key]
    }
  }
  env.NPM_CONFIG_REGISTRY = registry
  env.NPM_CONFIG_USERCONFIG = '/dev/null'
  env.NPM_CONFIG_GLOBALCONFIG = '/dev/null'
  return env
}

function checkNpmVersion(npmBin, env, allowOldNpm) {
  const result = spawnSync(npmBin, ['--version'], { env, encoding: 'utf8' })
  if (result.error) throw result.error
  if (result.status !== 0) {
    throw new Error(`npm --version failed with status ${result.status}: ${(result.stderr ?? '').trim()}`)
  }
  const versionText = (result.stdout ?? '').trim()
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
  return crypto.createHash('sha256').update(fs.readFileSync(filePath)).digest('hex')
}

function sha512Integrity(filePath) {
  const digest = crypto.createHash('sha512').update(fs.readFileSync(filePath)).digest()
  return {
    sri: `sha512-${digest.toString('base64')}`,
    hex: digest.toString('hex'),
  }
}

function assertArraysEqual(actual, expected, label) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error(`${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`)
  }
}

function verifyDist(distDir, expectedVersion, expectedManifestSha256) {
  if (fs.existsSync(path.join(distDir, '.npmrc'))) {
    throw new Error(`Refusing to publish: unexpected .npmrc found inside ${distDir}`)
  }
  const manifestPath = path.join(distDir, 'manifest.json')
  if (expectedManifestSha256 != null) {
    const actualManifestSha = sha256File(manifestPath)
    if (actualManifestSha !== expectedManifestSha256.toLowerCase()) {
      throw new Error(
        `manifest.json SHA-256 mismatch: expected ${expectedManifestSha256.toLowerCase()}, got ${actualManifestSha}`,
      )
    }
  }

  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'))
  if (manifest.schema !== 1 || manifest.version !== expectedVersion) {
    throw new Error(
      `manifest.json version mismatch: expected ${expectedVersion}, got ${manifest.version}`,
    )
  }
  if (!Array.isArray(manifest.packages)) {
    throw new Error('manifest.json is missing packages array')
  }
  const names = manifest.packages.map((p) => p.name)
  if (JSON.stringify(names) !== JSON.stringify(EXPECTED_ORDER)) {
    throw new Error(
      `manifest.json package order must publish platform packages before @bittensor/sdk; got ${JSON.stringify(names)}`,
    )
  }

  for (let idx = 0; idx < manifest.packages.length; idx += 1) {
    const entry = manifest.packages[idx]
    const spec = EXPECTED_PACKAGES[idx]
    if (entry.version !== expectedVersion) {
      throw new Error(`manifest entry ${entry.name} version ${entry.version} != ${expectedVersion}`)
    }
    if (entry.platformArchABI !== spec.platformArchABI) {
      throw new Error(
        `manifest entry ${entry.name} platformArchABI ${JSON.stringify(entry.platformArchABI)} != ${JSON.stringify(spec.platformArchABI)}`,
      )
    }
    if (
      typeof entry.filename !== 'string' ||
      entry.filename.length === 0 ||
      entry.filename.includes('/') ||
      entry.filename.includes('\\')
    ) {
      throw new Error(`Invalid filename in manifest: ${JSON.stringify(entry.filename)}`)
    }
    const tarballPath = path.join(distDir, entry.filename)
    if (path.dirname(tarballPath) !== distDir) {
      throw new Error(`Invalid filename in manifest: ${entry.filename}`)
    }
    const actualBytes = fs.statSync(tarballPath).size
    if (entry.bytes !== actualBytes) {
      throw new Error(
        `Byte size mismatch for ${entry.filename}: manifest=${entry.bytes}, actual=${actualBytes}`,
      )
    }
    const actualSha = sha256File(tarballPath)
    if (actualSha !== entry.sha256) {
      throw new Error(`Checksum mismatch for ${entry.filename}: ${actualSha} != ${entry.sha256}`)
    }

    const entries = execFileSync('tar', ['-tzf', tarballPath], { encoding: 'utf8' })
      .split('\n')
      .map((l) => l.trim())
      .filter(Boolean)
    const entrySet = new Set(entries)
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
    if (pkg.repository?.url !== EXPECTED_REPOSITORY_URL) {
      throw new Error(
        `Tarball ${entry.filename} repository.url is ${JSON.stringify(pkg.repository)}, expected ${EXPECTED_REPOSITORY_URL}`,
      )
    }

    if (entry.name === '@bittensor/sdk') {
      const strayNode = entries.filter((e) => e.endsWith('.node'))
      if (strayNode.length > 0) {
        throw new Error(`Refusing to publish @bittensor/sdk containing .node files: ${strayNode.join(', ')}`)
      }
      const strayMaps = entries.filter((e) => e.endsWith('.map'))
      if (strayMaps.length > 0) {
        throw new Error(`Refusing to publish @bittensor/sdk containing .map files: ${strayMaps.join(', ')}`)
      }
      const optDeps = pkg.optionalDependencies ?? {}
      if (Object.keys(optDeps).length !== PLATFORM_NAMES.length) {
        throw new Error(
          `@bittensor/sdk optionalDependencies must contain exactly ${PLATFORM_NAMES.length} platform packages; got ${JSON.stringify(optDeps)}`,
        )
      }
      for (const platPkg of PLATFORM_NAMES) {
        if (optDeps[platPkg] !== expectedVersion) {
          throw new Error(
            `@bittensor/sdk optionalDependencies[${platPkg}] must equal ${expectedVersion}`,
          )
        }
      }
    } else {
      const binaryEntry = `package/bittensor_sdk.${spec.platformArchABI}.node`
      if (!entrySet.has(binaryEntry)) {
        throw new Error(`Tarball ${entry.filename} is missing ${binaryEntry}`)
      }
      assertArraysEqual(pkg.os, spec.os, `${entry.name} os`)
      assertArraysEqual(pkg.cpu, spec.cpu, `${entry.name} cpu`)
      if (spec.libc) {
        assertArraysEqual(pkg.libc, spec.libc, `${entry.name} libc`)
      } else if (pkg.libc !== undefined) {
        throw new Error(`${entry.name} libc: expected undefined, got ${JSON.stringify(pkg.libc)}`)
      }
    }
  }
  return manifest.packages
}

function parseDerTlv(buf, pos = 0) {
  if (pos + 2 > buf.length) throw new Error('truncated DER TLV')
  const tag = buf[pos++]
  let len = buf[pos++]
  if (len & 0x80) {
    const n = len & 0x7f
    if (n === 0 || n > 4 || pos + n > buf.length) throw new Error('invalid DER length')
    len = 0
    for (let i = 0; i < n; i += 1) {
      len = (len << 8) | buf[pos++]
    }
  }
  const end = pos + len
  if (end > buf.length) throw new Error('DER value exceeds buffer')
  return { tag, value: buf.subarray(pos, end), next: end }
}

function decodeOid(raw) {
  if (raw.length === 0) throw new Error('empty OID')
  const vals = [Math.floor(raw[0] / 40), raw[0] % 40]
  let acc = 0
  for (let i = 1; i < raw.length; i += 1) {
    const byte = raw[i]
    acc = acc * 128 + (byte & 0x7f)
    if ((byte & 0x80) === 0) {
      vals.push(acc)
      acc = 0
    }
  }
  if ((raw[raw.length - 1] & 0x80) !== 0) throw new Error('truncated OID')
  return vals.join('.')
}

function extractFulcioExtensions(certDer) {
  const cert = parseDerTlv(certDer, 0)
  if (cert.tag !== 0x30 || cert.next !== certDer.length) {
    throw new Error('certificate is not a DER SEQUENCE')
  }
  const tbs = parseDerTlv(cert.value, 0)
  if (tbs.tag !== 0x30) throw new Error('tbsCertificate is not a DER SEQUENCE')

  const extensions = {}
  let pos = 0
  while (pos < tbs.value.length) {
    const field = parseDerTlv(tbs.value, pos)
    pos = field.next
    if (field.tag !== 0xa3) continue
    const extSeq = parseDerTlv(field.value, 0)
    if (extSeq.tag !== 0x30) throw new Error('extensions field is not a DER SEQUENCE')
    let epos = 0
    while (epos < extSeq.value.length) {
      const ext = parseDerTlv(extSeq.value, epos)
      epos = ext.next
      if (ext.tag !== 0x30) continue
      const oidTlv = parseDerTlv(ext.value, 0)
      if (oidTlv.tag !== 0x06) continue
      const oid = decodeOid(oidTlv.value)
      if (!oid.startsWith('1.3.6.1.4.1.57264.1.')) continue
      let valTlv = parseDerTlv(ext.value, oidTlv.next)
      if (valTlv.tag === 0x01) {
        valTlv = parseDerTlv(ext.value, valTlv.next)
      }
      if (valTlv.tag !== 0x04) continue
      if (valTlv.value.length > 0 && valTlv.value[0] === 0x0c) {
        const strTlv = parseDerTlv(valTlv.value, 0)
        if (strTlv.tag === 0x0c && strTlv.next === valTlv.value.length) {
          extensions[oid] = strTlv.value.toString('utf8')
          continue
        }
      }
      extensions[oid] = valTlv.value.toString('utf8')
    }
  }
  return extensions
}

function verifySlsaProvenanceDoc(doc, { name, version, sha512Hex, repository, allowedWorkflows, environment }) {
  const items = doc?.attestations
  if (!Array.isArray(items)) return false

  const expectedPurl = `pkg:npm/${name.replace('@', '%40')}@${version}`
  const expectedRepoUrl = `https://github.com/${repository}`
  const allowedPaths = new Set(allowedWorkflows.map((wf) => `.github/workflows/${wf}`))
  const expectedSub = `repo:${repository}:environment:${environment}`

  for (const att of items) {
    if (!att || typeof att !== 'object') continue
    if (att.predicateType !== SLSA_PROVENANCE_PREDICATE) continue
    const bundle = att.bundle
    const envelope = bundle?.dsseEnvelope
    if (
      !envelope ||
      envelope.payloadType !== 'application/vnd.in-toto+json' ||
      !Array.isArray(envelope.signatures) ||
      envelope.signatures.length === 0 ||
      typeof envelope.payload !== 'string'
    ) {
      continue
    }
    let statement
    try {
      statement = JSON.parse(Buffer.from(envelope.payload, 'base64').toString('utf8'))
    } catch {
      continue
    }
    if (
      statement?._type !== STATEMENT_TYPE ||
      statement?.predicateType !== SLSA_PROVENANCE_PREDICATE
    ) {
      continue
    }
    const subjects = statement.subject
    if (
      !Array.isArray(subjects) ||
      !subjects.some(
        (s) => s && s.name === expectedPurl && s.digest && s.digest.sha512 === sha512Hex,
      )
    ) {
      continue
    }
    const buildDef = statement.predicate?.buildDefinition
    const runDetails = statement.predicate?.runDetails
    if (
      buildDef?.buildType !== GITHUB_WORKFLOW_BUILD_TYPE ||
      runDetails?.builder?.id !== GITHUB_HOSTED_BUILDER_ID
    ) {
      continue
    }
    const workflow = buildDef?.externalParameters?.workflow
    if (workflow?.repository !== expectedRepoUrl || !allowedPaths.has(workflow?.path)) {
      continue
    }

    const vm = bundle?.verificationMaterial
    const certB64 =
      vm?.certificate?.rawBytes ?? vm?.x509CertificateChain?.certificates?.[0]?.rawBytes
    if (typeof certB64 !== 'string') continue
    let fulcio
    try {
      fulcio = extractFulcioExtensions(Buffer.from(certB64, 'base64'))
    } catch {
      continue
    }
    const issuer = fulcio[FULCIO_OID_ISSUER_V2] ?? fulcio[FULCIO_OID_ISSUER_V1]
    if (issuer !== GITHUB_OIDC_ISSUER) continue
    if (fulcio[FULCIO_OID_RUNNER_ENVIRONMENT] !== 'github-hosted') continue
    if (fulcio[FULCIO_OID_SOURCE_REPO_URI] !== expectedRepoUrl) continue
    if (FULCIO_OID_GITHUB_REPO in fulcio && fulcio[FULCIO_OID_GITHUB_REPO] !== repository) {
      continue
    }
    const signerUri = fulcio[FULCIO_OID_BUILD_SIGNER_URI] ?? ''
    if (!signerUri.startsWith(`${expectedRepoUrl}/${workflow.path}@`)) continue

    let envMatched = false
    if (FULCIO_OID_DEPLOYMENT_ENV in fulcio) {
      if (fulcio[FULCIO_OID_DEPLOYMENT_ENV] !== environment) continue
      envMatched = true
    }
    if (FULCIO_OID_OIDC_SUB in fulcio) {
      if (fulcio[FULCIO_OID_OIDC_SUB] !== expectedSub) continue
      envMatched = true
    }
    const ghEnv = buildDef?.internalParameters?.github?.environment
    if (ghEnv !== undefined && ghEnv !== null) {
      if (ghEnv !== environment) continue
      envMatched = true
    }
    if (!envMatched) continue

    return true
  }
  return false
}

function parseNpmJsonErrorCode(stdout, stderr) {
  if (stdout) {
    try {
      const parsed = JSON.parse(stdout)
      if (typeof parsed?.error?.code === 'string') {
        return parsed.error.code
      }
    } catch {
      // Fall through to structured stderr match.
    }
  }
  const m = /npm (?:ERR!|error) code ([A-Z0-9_]+)/i.exec(stderr)
  return m ? m[1].toUpperCase() : null
}

function checkDistTagNotDowngraded(npmBin, env, registry, name, expectedVersion, tag) {
  const result = spawnSync(
    npmBin,
    ['view', name, 'dist-tags', '--json', '--registry', registry],
    { env, encoding: 'utf8' },
  )
  if (result.error) throw result.error
  const stdout = (result.stdout ?? '').trim()
  const stderr = (result.stderr ?? '').trim()
  if (result.status !== 0) {
    if (parseNpmJsonErrorCode(stdout, stderr) === 'E404') {
      return
    }
    throw new Error(
      `npm view ${name} dist-tags failed with status ${result.status}: ${stderr || stdout}`,
    )
  }
  if (!stdout) return
  let distTags
  try {
    distTags = JSON.parse(stdout)
  } catch (err) {
    throw new Error(`Could not parse dist-tags JSON for ${name}: ${stdout}`, { cause: err })
  }
  if (!distTags || typeof distTags !== 'object' || Array.isArray(distTags)) {
    throw new Error(`Unexpected dist-tags response for ${name}: ${stdout}`)
  }
  const current = distTags[tag]
  if (typeof current === 'string' && SEMVER_RE.test(current)) {
    if (compareSemver(current, expectedVersion) > 0) {
      throw new Error(
        `Refusing to publish ${name}@${expectedVersion} under dist-tag "${tag}": registry dist-tag "${tag}" already points to newer version ${current}`,
      )
    }
  }
}

async function inspectPublishedVersion(
  npmBin,
  env,
  registry,
  name,
  version,
  localTarballPath,
  provenanceOpts,
) {
  const spec = `${name}@${version}`
  const result = spawnSync(npmBin, ['view', spec, '--json', '--registry', registry], {
    env,
    encoding: 'utf8',
  })
  if (result.error) throw result.error
  const stdout = (result.stdout ?? '').trim()
  const stderr = (result.stderr ?? '').trim()
  if (result.status !== 0) {
    if (parseNpmJsonErrorCode(stdout, stderr) === 'E404') {
      return { published: false }
    }
    throw new Error(`npm view ${spec} --json failed with status ${result.status}: ${stderr || stdout}`)
  }
  if (!stdout) {
    return { published: false }
  }

  let remote
  try {
    remote = JSON.parse(stdout)
  } catch (err) {
    throw new Error(`npm view ${spec} --json returned invalid JSON: ${stdout}`, { cause: err })
  }
  if (!remote || typeof remote !== 'object' || Array.isArray(remote)) {
    throw new Error(`npm view ${spec} --json returned unexpected shape`)
  }
  if (remote.name !== name || remote.version !== version) {
    throw new Error(
      `npm view ${spec} --json returned unexpected package metadata: ${remote.name}@${remote.version}`,
    )
  }

  const localDigest = sha512Integrity(localTarballPath)
  const remoteIntegrity = remote.dist?.integrity
  if (typeof remoteIntegrity !== 'string' || remoteIntegrity !== localDigest.sri) {
    throw new Error(
      `Refusing to skip ${spec}: published dist.integrity (${remoteIntegrity ?? 'missing'}) does not match local tarball SHA-512 SRI (${localDigest.sri})`,
    )
  }

  const attUrl = remote.dist?.attestations?.url
  const registryOrigin = new URL(registry).origin
  let parsedAttUrl
  try {
    parsedAttUrl = typeof attUrl === 'string' ? new URL(attUrl) : null
  } catch {
    parsedAttUrl = null
  }
  if (
    !parsedAttUrl ||
    parsedAttUrl.origin !== registryOrigin ||
    !parsedAttUrl.pathname.startsWith('/-/npm/v1/attestations/')
  ) {
    throw new Error(
      `Refusing to skip ${spec}: published version is missing a same-origin npm provenance attestations URL (${attUrl ?? 'missing'})`,
    )
  }

  const response = await fetch(parsedAttUrl.href, {
    headers: { accept: 'application/json', 'user-agent': 'subtensor-ts-publish/1' },
    signal: AbortSignal.timeout(30_000),
  })
  if (!response.ok) {
    throw new Error(
      `Refusing to skip ${spec}: failed to fetch provenance attestations from ${parsedAttUrl.href} (HTTP ${response.status})`,
    )
  }
  const attDoc = await response.json()
  const ok = verifySlsaProvenanceDoc(attDoc, {
    name,
    version,
    sha512Hex: localDigest.hex,
    repository: provenanceOpts.repository,
    allowedWorkflows: provenanceOpts.allowedWorkflows,
    environment: provenanceOpts.environment,
  })
  if (!ok) {
    throw new Error(
      `Refusing to skip ${spec}: published provenance attestation does not match ${provenanceOpts.repository} (${provenanceOpts.environment})`,
    )
  }
  return { published: true }
}

function isPublishConflict(stdout, stderr) {
  const combined = `${stdout}\n${stderr}`
  return /EPUBLISHCONFLICT|cannot publish over the previously published versions|You cannot publish over/i.test(
    combined,
  )
}

async function main() {
  const args = parseArgs(process.argv.slice(2))
  const distDir = path.resolve(args.distDir)
  const env = cleanNpmEnv(args.registry)
  const provenanceOpts = {
    repository: args.repository,
    allowedWorkflows: args.allowedWorkflows,
    environment: args.environment,
  }

  checkNpmVersion(args.npmBin, env, args.allowOldNpm)
  const packages = verifyDist(distDir, args.expectedVersion, args.expectedManifestSha256)

  for (const entry of packages) {
    const spec = `${entry.name}@${entry.version}`
    const tarballPath = path.join(distDir, entry.filename)

    if (args.tag && args.expectedVersion.includes('-')) {
      checkDistTagNotDowngraded(
        args.npmBin,
        env,
        args.registry,
        entry.name,
        args.expectedVersion,
        args.tag,
      )
    }

    const existing = await inspectPublishedVersion(
      args.npmBin,
      env,
      args.registry,
      entry.name,
      entry.version,
      tarballPath,
      provenanceOpts,
    )
    if (existing.published) {
      console.log(`skipping ${spec}: already published on npm with matching SHA-512 integrity and provenance`)
      continue
    }

    const publishArgs = [
      'publish',
      tarballPath,
      '--access',
      'public',
      '--provenance',
      '--registry',
      args.registry,
    ]
    if (args.tag) {
      publishArgs.push('--tag', args.tag)
    }
    if (args.dryRun) {
      publishArgs.push('--dry-run')
    }
    console.log(`publishing ${spec} (${entry.filename}) via npm OIDC Trusted Publishing`)
    const pubResult = spawnSync(args.npmBin, publishArgs, { env, encoding: 'utf8' })
    if (pubResult.stdout) process.stdout.write(pubResult.stdout)
    if (pubResult.stderr) process.stderr.write(pubResult.stderr)
    if (pubResult.error) throw pubResult.error
    if (pubResult.status !== 0) {
      if (!args.dryRun && isPublishConflict(pubResult.stdout ?? '', pubResult.stderr ?? '')) {
        console.warn(
          `npm publish reported an already-published conflict for ${spec}; verifying remote integrity and provenance before skipping`,
        )
        const recheck = await inspectPublishedVersion(
          args.npmBin,
          env,
          args.registry,
          entry.name,
          entry.version,
          tarballPath,
          provenanceOpts,
        )
        if (recheck.published) {
          console.log(
            `skipping ${spec}: concurrently published version matches local SHA-512 integrity and provenance`,
          )
          continue
        }
      }
      throw new Error(`npm publish failed for ${spec} with exit status ${pubResult.status}`)
    }
  }
}

main().catch((error) => {
  console.error(error instanceof Error ? error.message : error)
  process.exitCode = 1
})
