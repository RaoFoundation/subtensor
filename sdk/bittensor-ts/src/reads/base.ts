import type { Balance, BalanceLike } from '../balance'
import type { ScaleValue } from '../types'

export type ReadDescriptor = readonly [string, string]
/** A decoded chain record. Field names are runtime-version dependent. */
export type ChainRecord = Record<string, any>
export interface ReadView {
  readonly block?: number | (() => Promise<number>)
  /** Decode display addresses with the shared Rust AccountId implementation. */
  decodeAddress?(address: string): Uint8Array
  /** Whether storage exists in the selected block's metadata, independent of its stored value. */
  hasStorage?(item: ReadDescriptor): Promise<boolean>
  query(item: ReadDescriptor, params?: ScaleValue[]): Promise<any>
  queryMap(item: ReadDescriptor, params?: ScaleValue[]): Promise<Array<[any, any]>>
  queryBatch(item: ReadDescriptor, sets: ScaleValue[][]): Promise<any[]>
  runtime(item: ReadDescriptor, params?: ScaleValue[]): Promise<any>
  constant(item: ReadDescriptor): Promise<any>
  moduleError?(moduleIndex: number, errorIndex: number): Promise<{ name: string; docs: string[] }>
  at(block?: number | null): Promise<ReadView>
  balance(rao: BalanceLike, netuid?: number, symbol?: string | null): Balance
  timestamp(): Promise<Date>
  blockTime(): Promise<number>
  isFastBlocks(): Promise<boolean>
  blockInfo(block?: number | string | null): Promise<any>
}
export const st = (name: string): ReadDescriptor => ['SubtensorModule', name]
export const api = (name: string, method: string): ReadDescriptor => [name, method]
export const integer = (value: any): bigint => {
  if (value == null) return 0n
  if (typeof value === 'boolean') return value ? 1n : 0n
  if (typeof value === 'number' && !Number.isSafeInteger(value)) throw new RangeError('chain integer exceeds safe precision')
  return BigInt(value)
}
export const num = (value: any): number => {
  const out = Number(value ?? 0)
  if (!Number.isSafeInteger(out)) throw new RangeError('chain integer exceeds safe precision; use bigint')
  return out
}
export const fixedBits = (value: any): bigint => integer(typeof value === 'object' && value !== null ? value.bits : value)
/** Divide two bigints without converting large inputs to IEEE-754 floats first. */
export function bigintRatio(numerator: bigint, denominator: bigint): number {
  if (denominator === 0n) return 0
  const neg = (numerator < 0n) !== (denominator < 0n)
  const n = numerator < 0n ? -numerator : numerator
  const d = denominator < 0n ? -denominator : denominator
  if (n === 0n) return 0
  const scale = 18
  const scaled = (n * (10n ** BigInt(scale))) / d
  if (scaled === 0n) {
    const shift = Math.max(0, d.toString(2).length - n.toString(2).length + 60)
    const q = (n << BigInt(shift)) / d
    const val = Number(q) * (2 ** -shift)
    return neg ? -val : val
  }
  const text = scaled.toString().padStart(scale + 1, '0')
  const val = Number(`${text.slice(0, -scale)}.${text.slice(-scale)}`)
  return neg ? -val : val
}
export const raoToNumber = (rao: bigint): number => bigintRatio(rao, 1_000_000_000n)
export const fixed = (value: any, bits = 64): number => bigintRatio(fixedBits(value), 1n << BigInt(bits))
export const min = (a: bigint, b: bigint): bigint => a < b ? a : b
export const max = (a: bigint, b: bigint): bigint => a > b ? a : b
export const blockOf = (view: ReadView): number => {
  if (typeof view.block !== 'number') throw new Error('read requires a block-pinned view')
  return view.block
}
export const bal = (view: ReadView, value: any, netuid = 0): Balance => view.balance(integer(value), netuid)
export const keyOf = (key: any): any => Array.isArray(key) && key.length === 1 ? key[0] : key
function isByteArray(value: unknown): value is Array<number | bigint> {
  return Array.isArray(value) && value.every(v =>
    (typeof v === 'number' && Number.isInteger(v) && v >= 0 && v <= 255) ||
    (typeof v === 'bigint' && v >= 0n && v <= 255n),
  )
}
export const textRecord = (value: ChainRecord | null | undefined): ChainRecord | null => value ? Object.fromEntries(Object.entries(value).map(([k, v]) => [k, utf8Text(v)])) : null
export function utf8Text(value: any): any {
  let bytes: Uint8Array
  if (typeof value === 'string' && /^0x(?:[0-9a-f]{2})*$/i.test(value)) bytes = fromHex(value)
  else if (value instanceof Uint8Array) bytes = value
  else if (isByteArray(value)) bytes = Uint8Array.from(value.map(Number))
  else return value
  try { return new TextDecoder('utf-8', { fatal: true }).decode(bytes) }
  catch { return toHex(bytes) }
}
export function decodeMetagraphTexts<T>(graph: T): T {
  if (graph == null || typeof graph !== 'object' || Array.isArray(graph)) return graph
  const record = graph as ChainRecord
  const out: ChainRecord = { ...record }
  if ('name' in record) out.name = utf8Text(record.name)
  if ('symbol' in record) out.symbol = utf8Text(record.symbol)
  if ('identity' in record && record.identity != null && typeof record.identity === 'object') {
    out.identity = textRecord(record.identity as ChainRecord)
  }
  if ('identities' in record && Array.isArray(record.identities)) {
    out.identities = record.identities.map((item: unknown) =>
      item != null && typeof item === 'object' ? textRecord(item as ChainRecord) : item,
    )
  }
  return out as T
}
export function withBigIntJson<T extends object>(record: T): T {
  Object.defineProperty(record, 'toJSON', {
    enumerable: false,
    configurable: true,
    value(this: Record<string, unknown>) {
      return Object.fromEntries(
        Object.entries(this).map(([key, entry]) => [key, typeof entry === 'bigint' ? entry.toString() : entry]),
      )
    },
  })
  return record
}
export function absentFeature(error: unknown): boolean {
  return error instanceof Error && /(?:not found|unknown (?:storage|runtime|method)|unavailable|does not exist|not supported)/i.test(error.message)
}
/** Strict metadata-absence check that never swallows RPC, transport, or timeout failures. */
export function missingMetadataFeature(error: unknown): boolean {
  return error instanceof Error && /(?:not found|unknown (?:storage|runtime|method)|does not exist|runtime api .* not supported)/i.test(error.message)
}

export const fromHex = (value: string): Uint8Array => Uint8Array.from((value.replace(/^0x/, '').match(/.{2}/g) ?? []).map(byte => parseInt(byte, 16)))
export const toHex = (bytes: Uint8Array): string => '0x' + Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('')
