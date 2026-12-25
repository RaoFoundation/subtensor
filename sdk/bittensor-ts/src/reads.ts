import { READ_CATALOG, type ReadName, type ReadParams } from './read-catalog'
import { type ReadView } from './reads/base'
import { accountReads } from './reads/accounts'
import { subnetReads } from './reads/subnets'
import { stakingReads } from './reads/staking'
import { epochReads } from './reads/epochs'
import { delegationReads } from './reads/delegation'
import { leasingReads } from './reads/leasing'
import { collateralReads } from './reads/collateral'
import { rootReads } from './reads/root'
import { lockReads } from './reads/locks'
import { identityReads } from './reads/identity'
import { weightReads } from './reads/weights'
import { gammaReads } from './reads/gamma'
import { lendingReads } from './reads/lending'
import { railsReads } from './reads/rails'

export { READ_CATALOG }
export type { ReadName, ReadParams, ReadView }
export type { ReadAddress } from './read-catalog'
export type { ReadStakePosition, StakeValuation } from './reads/staking'
export type { SubnetLifecycleState } from './reads/subnets'
export const READ_HANDLERS = { ...accountReads, ...subnetReads, ...stakingReads, ...epochReads, ...delegationReads, ...leasingReads, ...collateralReads, ...rootReads, ...lockReads, ...identityReads, ...weightReads, ...gammaReads, ...lendingReads, ...railsReads }
export type ReadArgs<Name extends ReadName> = {} extends ReadParams[Name] ? [params?: ReadParams[Name]] : [params: ReadParams[Name]]
export type ReadResult<Name extends ReadName> = Awaited<ReturnType<(typeof READ_HANDLERS)[Name]>>
// Compile-time exhaustiveness: adding a Python read to the catalog requires an implementation.
const exhaustive: Record<ReadName, (view: ReadView, params: any) => Promise<any>> = READ_HANDLERS
void exhaustive

const U64_MAX = (1n << 64n) - 1n

export function snapshotReadValue(value: unknown, active = new Set<object>()): unknown {
  if (value === null || typeof value !== 'object') return value
  if (Array.isArray(value)) return Object.freeze(value.map(entry => snapshotReadValue(entry, active)))
  const proto = Object.getPrototypeOf(value)
  if (proto !== Object.prototype && proto !== null) return value
  if (active.has(value)) return value
  const descriptors = Object.getOwnPropertyDescriptors(value)
  // Accessor-backed objects (e.g. wallets with lazily unlocked keys) are live views:
  // never invoke their getters; pass them through untouched.
  if (Object.values(descriptors).some(d => d.get !== undefined || d.set !== undefined)) return value
  active.add(value)
  try {
    const copy: Record<string, unknown> = proto === null ? Object.create(null) : {}
    for (const key of Object.keys(value)) {
      Object.defineProperty(copy, key, {
        value: snapshotReadValue(descriptors[key].value, active),
        enumerable: true,
        writable: true,
        configurable: true,
      })
    }
    return Object.freeze(copy)
  } finally {
    active.delete(value)
  }
}

export function listReads() { return READ_CATALOG.map(row => ({ ...row, params: { ...row.params }, defaults: { ...row.defaults } })) }
export async function dispatchRead<Name extends ReadName>(view: ReadView, name: Name, ...args: ReadArgs<Name>): Promise<ReadResult<Name>>
export async function dispatchRead(view: ReadView, name: string, params?: Record<string, unknown>): Promise<unknown>
export async function dispatchRead(view: ReadView, name: string, params: Record<string, unknown> = {}): Promise<unknown> {
  const spec = READ_CATALOG.find(row => row.name === name)
  if (!spec) throw new Error(`unknown read ${name}`)
  const frozenParams = snapshotReadValue(params) as Record<string, unknown>
  let rawParams = frozenParams
  if (name === 'quote_open_short' && 'alpha' in frozenParams) {
    if ('amount_alpha' in frozenParams && frozenParams.amount_alpha !== undefined && frozenParams.alpha !== undefined) {
      throw new TypeError('quote_open_short: pass amount_alpha or alpha, not both')
    }
    const { alpha, ...rest } = frozenParams
    rawParams = alpha === undefined ? rest : { ...rest, amount_alpha: alpha }
  }
  for (const key of Object.keys(rawParams)) if (!(key in spec.params)) throw new TypeError(`unknown parameter ${key} for ${name}`)
  const normalized: Record<string, unknown> = { ...spec.defaults, ...rawParams }
  for (const [key, kind] of Object.entries(spec.params)) {
    let value = normalized[key]
    if (key.endsWith('_ss58s') && Array.isArray(value)) value = normalized[key] = await Promise.all(value.map(entry => readAddress(entry, key)))
    else if (key.endsWith('_ss58') && value != null) value = normalized[key] = await readAddress(value, key)
    if (value == null) {
      if (!(key in spec.defaults)) throw new TypeError(`missing parameter ${key} for ${name}`)
      continue
    }
    if (kind === 'integer') {
      if (typeof value === 'bigint') {
        if (!key.endsWith('_raw') || value < 0n || value > U64_MAX) throw new TypeError(`${key} must be a non-negative u64 integer`)
      } else if (!Number.isSafeInteger(value) || Number(value) < 0) {
        throw new TypeError(`${key} must be a non-negative safe integer`)
      }
    }
    if (kind === 'boolean' && typeof value !== 'boolean') throw new TypeError(`${key} must be boolean`)
    if (kind === 'string' && typeof value !== 'string') throw new TypeError(`${key} must be a string`)
    if (kind === 'array' && !Array.isArray(value)) throw new TypeError(`${key} must be an array`)
    if (kind === 'number' && typeof value !== 'number' && typeof value !== 'string') throw new TypeError(`${key} must be an amount`)
  }
  // A read and all its dependent requests use the same block, including fallback paths.
  return READ_HANDLERS[name as ReadName](await view.at(), Object.freeze(normalized) as never)
}

export async function readAddress(value: unknown, param: string, seen = new Set<object>()): Promise<string> {
  if (typeof value === 'string') return value
  if (value == null || typeof value !== 'object') throw new TypeError(`${param} must be an address or public key-bearing object`)
  if (seen.has(value)) throw new TypeError(`${param} contains a cyclic public wallet key`)
  seen.add(value)
  const record = value as Record<string, unknown>
  const address = record.ss58Address ?? record.ss58_address ?? record.address
  if (typeof address === 'string') return address
  const publicKey = record[param.includes('hotkey') ? 'hotkeypub' : 'coldkeypub']
  if (publicKey != null && publicKey !== value) return readAddress(await publicKey, param, seen)
  throw new TypeError(`${param} must expose an address or a public wallet key`)
}
