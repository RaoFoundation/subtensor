import { evaluatePolicy } from './policy'
import { missingMetadataFeature, fromHex } from './reads/base'
import { ChainError } from './transport'
import type { IntentDescriptor, IntentReader } from './intents'
import { POLICY_CATALOG } from './policy-catalog'

const PROXY_TYPES: readonly string[] = POLICY_CATALOG.transaction.proxy_types
const UNCAPPED_BURNED_REGISTRATION = new Set(['register', 'burned_register'])
const ALL_BURNED_REGISTRATION = new Set(['register', 'burned_register', 'register_limit'])

/** Proxy types that never receive the universal MevShield.submit_encrypted fee grant. */
export const SHIELD_CARRIER_EXCLUDED_PROXY_TYPES: ReadonlySet<string> = new Set([
  'Validate',
  'Weights',
  'Triumvirate',
  'Senate',
  'Governance',
  'RootWeights',
  'GammaSpend',
])

export interface CarrierOptions {
  proxiedCarrier?: boolean
  carrierReal?: string
  carrierProxyType?: string | null
  proxyFor?: string
  proxyType?: string | null
  op?: string
  mevShield?: boolean
}

export interface ResolvedCarrierTarget {
  readonly carrierReal?: string
  readonly carrierProxyType?: string | null
}

/** Validate carrier proxy options across semantic workflows and raw submissions. */
export function validateCarrierOptions(options: CarrierOptions): void {
  if (options.proxiedCarrier) {
    if (!options.proxyFor) throw new RangeError('proxiedCarrier requires proxyFor: the real account to act for')
    if (options.op && ['multisig_threshold_1', 'multisig_execute', 'multisig_approve'].includes(options.op)) {
      throw new RangeError('proxiedCarrier cannot apply to a multisig approval: the multisig, not its signer, holds any proxy')
    }
    if (options.carrierReal != null && options.carrierReal !== options.proxyFor) {
      throw new RangeError('proxiedCarrier conflicts with an explicit carrierReal')
    }
  }
  if (options.carrierProxyType != null) {
    if (!PROXY_TYPES.includes(options.carrierProxyType)) throw new TypeError(`unknown proxy type ${options.carrierProxyType}`)
    if (options.carrierReal == null && !options.proxiedCarrier) {
      throw new RangeError('carrierProxyType requires carrierReal: only a proxied carrier names one')
    }
  }
  if (options.carrierReal != null && options.mevShield === false) {
    throw new RangeError('carrierReal requires mevShield: true: it wraps the Shield carrier')
  }
}

/** Resolve whether the MevShield carrier should be wrapped in Proxy.proxy. */
export function resolveCarrierTarget(options: CarrierOptions): ResolvedCarrierTarget {
  validateCarrierOptions(options)
  if (options.proxiedCarrier) {
    return options.mevShield === false
      ? {}
      : { carrierReal: options.proxyFor, carrierProxyType: options.proxyType ?? null }
  }
  if (options.carrierReal != null) {
    return { carrierReal: options.carrierReal, carrierProxyType: options.carrierProxyType ?? null }
  }
  return {}
}

/** Compose the Shield carrier call, optionally wrapped in one Proxy.proxy frame. */
export function composeShieldCarrierDescriptor(ciphertext: Uint8Array, carrierReal?: string, carrierProxyType?: string | null): IntentDescriptor {
  const carrier: IntentDescriptor = { pallet: 'MevShield', call: 'submit_encrypted', params: { ciphertext } }
  if (!carrierReal) {
    if (carrierProxyType != null) throw new RangeError('carrierProxyType requires carrierReal: only a proxied carrier names one')
    return carrier
  }
  if (carrierProxyType != null && !PROXY_TYPES.includes(carrierProxyType)) throw new TypeError(`unknown proxy type ${carrierProxyType}`)
  return { pallet: 'Proxy', call: 'proxy', params: { real: carrierReal, force_proxy_type: carrierProxyType ?? null, call: carrier } }
}

/** Refuse fallback to unshielded account registration once PQ Aura rotation is scheduled. */
export async function ensureShieldFallbackAllowed(reader: Pick<IntentReader, 'storageExists' | 'hasStorage'>, blockHash?: string): Promise<void> {
  if (!reader.storageExists) return
  if (reader.hasStorage && blockHash && !await reader.hasStorage('AdminUtils', 'PqAuraFromSlot', blockHash)) return
  let scheduled = false
  try {
    scheduled = await reader.storageExists('AdminUtils', 'PqAuraFromSlot', [], blockHash ?? '')
  } catch (error) {
    if (missingMetadataFeature(error)) return
    throw error
  }
  if (scheduled) {
    throw new ChainError('MEV Shield has no announced key for the upcoming PQ Aura author. Retry when MevShield.NextKey is available, or explicitly choose unshielded submission.')
  }
}

function asDescriptor(node: unknown): IntentDescriptor | null {
  if (node == null || typeof node !== 'object') return null
  const record = node as Record<string, unknown>
  if (typeof record.pallet === 'string' && typeof record.call === 'string' && record.params && typeof record.params === 'object') {
    return record as unknown as IntentDescriptor
  }
  if (typeof record.call_module === 'string' && typeof record.call_function === 'string') {
    const params: Record<string, unknown> = {}
    if (Array.isArray(record.call_args)) {
      for (const arg of record.call_args) {
        if (arg && typeof arg === 'object' && 'name' in arg) params[String((arg as any).name)] = (arg as any).value
      }
    } else if (record.args && typeof record.args === 'object') {
      Object.assign(params, record.args)
    }
    return { pallet: record.call_module, call: record.call_function, params }
  }
  const keys = Object.keys(record)
  if (keys.length === 1) {
    const pallet = keys[0]!
    const inner = record[pallet]
    if (inner && typeof inner === 'object' && !Array.isArray(inner)) {
      const fnKeys = Object.keys(inner as Record<string, unknown>)
      if (fnKeys.length === 1) {
        const fn = fnKeys[0]!
        const params = (inner as Record<string, unknown>)[fn]
        if (params && typeof params === 'object' && !Array.isArray(params)) {
          return { pallet, call: fn, params: params as Record<string, unknown> }
        }
      }
    }
  }
  return null
}

function walkCallDescriptors(node: unknown, depth = 0, out: IntentDescriptor[] = []): IntentDescriptor[] {
  if (depth > 64) throw new RangeError('call nesting exceeds 64')
  const desc = asDescriptor(node)
  if (!desc) return out
  out.push(desc)
  const fields = evaluatePolicy<{ fields: string[] }>('protected.registration_node', { pallet: desc.pallet, call: desc.call, expanded: true }).fields
  for (const field of fields) {
    const value = desc.params[field]
    const children = field === 'calls' && Array.isArray(value) ? value : [value]
    for (const child of children) {
      if (child != null && !(child instanceof Uint8Array)) walkCallDescriptors(child, depth + 1, out)
    }
  }
  return out
}

/** Extract a descriptor-like object from IntentDescriptor, IntentCall, tuple, or encoded bytes. */
export function callDescriptorFromInput(call: unknown, decodeCall?: (data: Uint8Array) => unknown): unknown {
  if (call instanceof Uint8Array) return decodeCall?.(call)
  if (call && typeof call === 'object' && 'native' in call) {
    const n = (call as { native?: { pallet?: unknown; callFunction?: unknown; params?: unknown } }).native
    if (n && typeof n.pallet === 'string' && typeof n.callFunction === 'string') {
      return { pallet: n.pallet, call: n.callFunction, params: n.params ?? {} }
    }
  }
  if (Array.isArray(call) && typeof call[0] === 'string' && typeof call[1] === 'string') {
    return { pallet: call[0], call: call[1], params: call[2] ?? {} }
  }
  return call
}

/** Whether a call input or decoded payload has inspectable pallet/call identity. */
export function hasCallIdentity(node: unknown): boolean {
  return asDescriptor(node) != null
}

/** Reject raw uncapped burned registrations and stored burned registrations in Crowdloan.create. */
export function validateRawRegistrationCall(call: unknown): { requiresShield: boolean } {
  const descriptors = walkCallDescriptors(call)
  let requiresShield = false
  for (const desc of descriptors) {
    if (desc.pallet === 'Crowdloan' && desc.call === 'create' && desc.params.call != null) {
      for (const nested of walkCallDescriptors(desc.params.call, 1)) {
        if (nested.pallet === 'SubtensorModule' && ALL_BURNED_REGISTRATION.has(nested.call)) {
          throw new RangeError('Crowdloan finalization cannot include burned registration')
        }
      }
    }
    if (desc.pallet === 'SubtensorModule' && UNCAPPED_BURNED_REGISTRATION.has(desc.call)) {
      throw new RangeError('use SubtensorModule.register_limit with limit_price in RAO for burned registration')
    }
    if (desc.pallet === 'SubtensorModule' && desc.call === 'register_limit') requiresShield = true
  }
  return { requiresShield }
}

function sameAddress(reader: Pick<IntentReader, 'decodeAddress'>, left: string, right: string): boolean {
  if (left === right) return true
  if (!reader.decodeAddress) return false
  const a = reader.decodeAddress(left), b = reader.decodeAddress(right)
  return a.length === b.length && a.every((byte, index) => byte === b[index])
}

async function storagePresent(reader: IntentReader, pallet: string, item: string, params: unknown[], blockHash: string): Promise<boolean> {
  if (reader.storageExists) {
    try {
      return await reader.storageExists(pallet, item, params, blockHash)
    } catch (error) {
      if (missingMetadataFeature(error)) return false
      throw error
    }
  }
  try {
    return await reader.query(pallet, item, params, blockHash) != null
  } catch (error) {
    if (missingMetadataFeature(error)) return false
    throw error
  }
}

async function pqCommitmentOf(reader: IntentReader, account: string, blockHash: string): Promise<unknown> {
  try {
    return await reader.query('PqKeys', 'PqCommitmentOf', [account], blockHash)
  } catch (error) {
    if (missingMetadataFeature(error)) return null
    throw error
  }
}

function isNonzeroMldsa65Commitment(record: unknown): boolean {
  if (record == null || typeof record !== 'object') return false
  const obj = record as Record<string, unknown>
  const algRaw = obj.alg
  const alg = typeof algRaw === 'object' && algRaw != null ? Object.keys(algRaw as Record<string, unknown>)[0] : typeof algRaw === 'string' ? algRaw : undefined
  if (alg !== 'MlDsa65' && alg !== 'mlDsa65') return false
  const value = obj.hash
  let bytes: Uint8Array
  if (typeof value === 'string') bytes = fromHex(value)
  else if (value instanceof Uint8Array) bytes = value
  else if (Array.isArray(value)) bytes = Uint8Array.from(value.map(Number))
  else return false
  return bytes.length > 0 && bytes.some(byte => byte !== 0)
}

async function proxyAccountPolicyAllows(reader: IntentReader, real: string, delegate: string, blockHash: string): Promise<boolean> {
  const [realMldsa, realDerived, realHashed, realStateless, realPqKey, realCommitment] = await Promise.all([
    storagePresent(reader, 'HashedAccounts', 'MlDsaAccounts', [real], blockHash),
    storagePresent(reader, 'HashedAccounts', 'DerivedAuthorities', [real], blockHash),
    storagePresent(reader, 'HashedAccounts', 'Accounts', [real], blockHash),
    storagePresent(reader, 'HashedAccounts', 'StatelessPqAuthorities', [real], blockHash),
    storagePresent(reader, 'PqKeys', 'PqKeyOf', [real], blockHash),
    pqCommitmentOf(reader, real, blockHash),
  ])
  const realNonEccPq = realPqKey || isNonzeroMldsa65Commitment(realCommitment)
  const realPqBound = realPqKey || realCommitment != null
  let floor: 'pq' | 'committed' | 'unrestricted'
  if (realMldsa || realDerived) floor = 'pq'
  else if (realHashed) floor = realNonEccPq || realStateless ? 'pq' : 'committed'
  else if (realStateless || realNonEccPq) floor = 'pq'
  else if (realPqBound) floor = 'committed'
  else return true

  const [delVerified, delMldsa, delStateless, delPqKey, delHashed, delDerived, delCommitment] = await Promise.all([
    storagePresent(reader, 'HashedAccounts', 'VerifiedDerivedPq', [delegate], blockHash),
    storagePresent(reader, 'HashedAccounts', 'MlDsaAccounts', [delegate], blockHash),
    storagePresent(reader, 'HashedAccounts', 'StatelessPqAuthorities', [delegate], blockHash),
    storagePresent(reader, 'PqKeys', 'PqKeyOf', [delegate], blockHash),
    storagePresent(reader, 'HashedAccounts', 'Accounts', [delegate], blockHash),
    storagePresent(reader, 'HashedAccounts', 'DerivedAuthorities', [delegate], blockHash),
    pqCommitmentOf(reader, delegate, blockHash),
  ])
  const delNonEccPq = delPqKey || isNonzeroMldsa65Commitment(delCommitment)
  const delPqBound = delPqKey || delCommitment != null
  if (floor === 'pq') return Boolean(delVerified || delMldsa || delStateless || delNonEccPq)
  return Boolean(delHashed || delMldsa || delDerived || delStateless || delPqBound)
}

function proxyTypeName(raw: unknown): string {
  if (typeof raw === 'string') return raw
  if (raw != null && typeof raw === 'object') return Object.keys(raw as Record<string, unknown>)[0] ?? ''
  return ''
}

/** Resolve whether `real` sponsors `delegate`'s proxied MevShield carrier fee at one block. */
export async function resolveShieldCarrierFeePayer(reader: IntentReader, real: string, delegate: string, blockHash?: string): Promise<string> {
  const pinnedBlock = blockHash ?? await reader.blockHash?.() ?? ''
  if (!await storagePresent(reader, 'Proxy', 'RealPaysFeeConsentV1', [real, delegate], pinnedBlock)) return delegate
  if (!await proxyAccountPolicyAllows(reader, real, delegate, pinnedBlock)) return delegate
  let proxiesRaw: unknown
  try {
    proxiesRaw = await reader.query('Proxy', 'Proxies', [real], pinnedBlock)
  } catch (error) {
    if (missingMetadataFeature(error)) return delegate
    throw error
  }
  const grants = Array.isArray(proxiesRaw) && Array.isArray(proxiesRaw[0]) ? proxiesRaw[0] : Array.isArray(proxiesRaw) ? proxiesRaw : []
  for (const entry of grants) {
    if (!entry || typeof entry !== 'object') continue
    const grant = entry as Record<string, unknown>
    if (grant.delegate == null || !sameAddress(reader, String(grant.delegate), delegate)) continue
    if (Number(grant.delay ?? 0) !== 0) continue
    if (SHIELD_CARRIER_EXCLUDED_PROXY_TYPES.has(proxyTypeName(grant.proxy_type))) continue
    return real
  }
  return delegate
}
