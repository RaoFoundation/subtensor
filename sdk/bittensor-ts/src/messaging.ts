// Off-chain account messaging over Subtensor's chain-gated statement store.

import { messagingCall as rawMessagingCall } from '#bittensor-messaging'
import { bytesHex, hexBytes } from './portable'

export type MessagingBytesLike = string | Uint8Array
export type MessagingSpaceRef = MessagingBytesLike | number | { id: string; netuid?: number | null } | null
export type MessagingGroupRef = MessagingBytesLike | GroupInfo

export interface MessagingKeypairLike {
  readonly ss58Address: string
  nativeHandle?(): unknown
  wasmHandle?(): unknown
}

export type MessagingSigner =
  | MessagingKeypairLike
  | { coldkey?: MessagingKeypairLike; hotkey?: MessagingKeypairLike; keypair?: MessagingKeypairLike }

export type MessagingScope =
  | { kind: 'public'; space: string; channelId: number }
  | { kind: 'moderation'; space: string }
  | { kind: 'private'; topic: string }

export type MessagingFilter =
  | { type: 'ids'; ids: string[] }
  | {
      type: 'scopes'
      scopes: MessagingScope[]
      authors?: string[]
      since?: number
      before?: [number, string]
      limit?: number
    }
  | {
      type: 'authors'
      authors: string[]
      since?: number
      before?: [number, string]
      limit?: number
    }

export type ModAction =
  | { kind: 'remove'; target: string }
  | { kind: 'ban'; account: string; active: boolean }

export interface MessagingChannelInfo {
  id: number
  name: string
  post: string | { MinStake: bigint }
}

export interface MessagingSpaceInfo {
  netuid: number | null
  id: string
  owner: string | null
  channels: MessagingChannelInfo[]
  moderators: string[]
}

export interface StatementSubmitResult {
  status: 'new' | 'known' | 'malformed' | 'refused' | 'internalError' | string
  reason?: string
  ok: boolean
}

export interface StatementPage {
  statements: string[]
  nextCursor: [number, string] | null
  truncated: boolean
}

export type StatementEvent =
  | { kind: 'page'; page: StatementPage }
  | { kind: 'caughtUp'; caughtUp: boolean }
  | { kind: 'statement'; statement: string }

export interface AccountStatus {
  usedBytes: number
  budgetBytes: number
  remainingBytes: number
  tokenBucketBytes: number
}

export interface StatementStatus {
  archive: boolean
  retentionMs: number
  maxStoreBytes: number
  globalBytes: number
  diskHorizonMs: number
  caughtUp: boolean
  account: AccountStatus | null
}

export interface VerifiedMessage {
  id: string
  author: string
  authorHex: string
  signer: string
  timeMs: number
  data: Uint8Array
  text: string | null
  spaceId?: string
  channelId?: number
  replyTo?: string
  kind?: string
  meta?: Record<string, unknown>
}

export interface VerifiedRecord {
  id: string
  author: string
  authorHex: string
  signer: string
  slot: string
  timeMs: number
  data: Uint8Array
  text: string | null
  json: unknown
}

export interface ConversationSummary {
  peer: string
  peerHex: string
  lastMessage: VerifiedMessage
  messageCount: number
}

export interface AuthorProfile {
  account: string
  accountHex: string
  displayName: string | null
  bio: string | null
  ownedSubnets: number[]
  moderatedSubnets: (number | null)[]
  profile: Record<string, unknown> | null
}

export interface VerifiedModAction {
  id: string
  author: string
  authorHex: string
  signer: string
  timeMs: number
  action: ModAction
}

export interface MessagePage {
  messages: VerifiedMessage[]
  nextCursor: [number, string] | null
  truncated: boolean
}

export interface SentStatement {
  id: string
  raw: string
  result: StatementSubmitResult
}

export interface GroupInfo {
  groupKey: string
  topic: string
}

export type LiveMessageEvent =
  | { kind: 'page'; page: MessagePage }
  | { kind: 'caughtUp'; caughtUp: boolean }
  | { kind: 'message'; message: VerifiedMessage }

export type FeedTarget =
  | { kind: 'public'; space: MessagingSpaceRef; channelId?: number }
  | { kind: 'group'; groupKey: MessagingGroupRef }
  | { kind: 'inbox' }
  | { kind: 'dm'; peer: MessagingBytesLike }

export type FeedConversation =
  | { kind: 'public'; spaceId: string; channelId: number }
  | { kind: 'group'; groupKey: string; topic: string }
  | { kind: 'dm'; peer: string; peerHex: string; ambiguousPeers?: string[] }

export type FeedEvent =
  | { kind: 'message'; conversation: FeedConversation; message: VerifiedMessage }
  | { kind: 'caughtUp'; caughtUp: boolean }
  | { kind: 'gap'; scopes: MessagingScope[]; cursor: [number, string] | null }
  | { kind: 'error'; error: Error; retrying: boolean }

export interface FeedOptions {
  signer?: MessagingSigner
  author?: MessagingBytesLike | null
  useHotkey?: boolean
  since?: number
  signal?: AbortSignal
  reconnect?: boolean
  onError?: (error: Error, retrying: boolean) => void
}

export interface MessagingFeed extends AsyncIterable<FeedEvent> {
  add(targets: FeedTarget | FeedTarget[]): Promise<void>
  remove(targets: FeedTarget | FeedTarget[]): Promise<void>
  setTargets(targets: FeedTarget[]): Promise<void>
  close(): Promise<void>
}

export interface MessagingCodecAdapter {
  publicKeyFromSs58(address: string): Uint8Array
  ss58FromPublic(publicKey: Uint8Array, format?: number): string
}

export interface MessagingHostClient {
  genesisHash(): Promise<string>
  query(pallet: string, item: string, params?: any[]): Promise<unknown>
  runtime(item: readonly [string, string], params?: any[]): Promise<unknown>
  rpc(method: string, params?: unknown[]): Promise<unknown>
  transport: {
    subscribe(
      subscribeMethod: string,
      params: unknown[],
      unsubscribeMethod: string,
      options?: { signal?: AbortSignal; resubscribe?: boolean },
    ): Promise<AsyncIterable<unknown> & { unsubscribe(): Promise<void> }>
  }
}

const REFUSAL_HINTS: Record<string, string> = {
  outOfWindow: 'timestamp outside node clock skew (60s) or 30-day retention window',
  unauthorized: 'signer not authorized, account below 0.1 TAO / neuron floor, or PostRule failed',
  removed: 'message was removed by a space moderator',
  banned: 'author is banned in this space',
  superseded: 'a newer statement already occupies this replacement slot',
  budgetExceeded: 'account byte quota exceeded; stake more TAO or let older messages age out',
  rateLimited: 'local ingress rate limit reached; retry shortly',
  malformed: 'invalid statement encoding, size limit exceeded, or bad signature',
  internalError: 'node statement store reported an internal error',
}

export class MessagingError extends Error {
  readonly kind: string
  readonly statementId?: string
  readonly reason?: string

  constructor(message: string, kind = 'messaging_error', statementId?: string, reason?: string) {
    super(message)
    this.name = 'MessagingError'
    this.kind = kind
    this.statementId = statementId
    this.reason = reason
  }
}

function checkSubmit(result: StatementSubmitResult, statementId: string, check: boolean): void {
  if (!check || result.ok) return
  const reason = result.reason ?? result.status
  const hint = REFUSAL_HINTS[reason]
  throw new MessagingError(
    `statement ${statementId} rejected: ${reason}${hint ? ` (${hint})` : ''}`,
    result.status,
    statementId,
    result.reason,
  )
}

function resolveKeypair(signer: MessagingSigner, useHotkey = false): MessagingKeypairLike {
  if (!signer || typeof signer !== 'object') {
    throw new MessagingError('expected a Keypair or wallet-like signer', 'invalid_key')
  }
  const direct = signer as MessagingKeypairLike
  if (typeof direct.nativeHandle === 'function' || typeof direct.wasmHandle === 'function') {
    return direct
  }
  const c = signer as { coldkey?: MessagingKeypairLike; hotkey?: MessagingKeypairLike; keypair?: MessagingKeypairLike }
  const chosen = useHotkey ? (c.hotkey ?? c.keypair) : (c.coldkey ?? c.keypair ?? c.hotkey)
  if (chosen && (typeof chosen.nativeHandle === 'function' || typeof chosen.wasmHandle === 'function')) {
    return chosen
  }
  throw new MessagingError('expected a Keypair or wallet-like signer', 'invalid_key')
}

export function messagingCall<T = Record<string, unknown>>(
  operation: string,
  payload: Record<string, unknown>,
  signer?: MessagingSigner | null,
  useHotkey = false,
): T {
  const kp = signer ? resolveKeypair(signer, useHotkey) : null
  const handle = kp ? (typeof kp.nativeHandle === 'function' ? kp.nativeHandle() : kp.wasmHandle!()) : undefined
  const raw = rawMessagingCall(operation, JSON.stringify(payload), handle)
  const resp = JSON.parse(raw) as { value?: T; error?: { kind?: string; message?: string } }
  if (resp.error) {
    throw new MessagingError(resp.error.message ?? 'messaging core error', resp.error.kind ?? 'error')
  }
  return resp.value as T
}

const utf8Encoder = new TextEncoder()
const utf8Decoder = new TextDecoder('utf-8', { fatal: true })

function toHex(value: MessagingBytesLike, expectedLen?: number, label = 'bytes'): string {
  if (!(value instanceof Uint8Array) && typeof value !== 'string') {
    throw new MessagingError(`${label} must be a hex string or Uint8Array`, 'type')
  }
  let raw: Uint8Array
  try {
    raw = value instanceof Uint8Array ? value : hexBytes(value.trim())
  } catch (err) {
    throw new MessagingError(`invalid ${label}: ${err instanceof Error ? err.message : String(err)}`, 'type')
  }
  if (expectedLen !== undefined && raw.length !== expectedLen) {
    throw new MessagingError(`${label} must be ${expectedLen} bytes, got ${raw.length}`, 'type')
  }
  return bytesHex(raw)
}

function groupKeyHex(value: MessagingGroupRef): string {
  const raw =
    value && typeof value === 'object' && !(value instanceof Uint8Array) && 'groupKey' in value
      ? value.groupKey
      : value
  return toHex(raw, 32, 'groupKey')
}

function channelIdU16(value: number): number {
  if (!Number.isInteger(value) || value < 0 || value > 0xffff) {
    throw new MessagingError(`channelId must be an integer in 0..65535, got ${value}`, 'type')
  }
  return value
}

function payloadHex(
  data: string | Uint8Array,
  envelope?: { replyTo?: MessagingBytesLike; kind?: string; meta?: Record<string, unknown> },
): string {
  if (typeof data !== 'string' && !(data instanceof Uint8Array)) {
    throw new MessagingError('message payload must be a string or Uint8Array', 'type')
  }
  if (envelope?.meta !== undefined && (typeof envelope.meta !== 'object' || envelope.meta === null || Array.isArray(envelope.meta))) {
    throw new MessagingError('meta must be a JSON object', 'type')
  }
  if (!envelope || (envelope.replyTo === undefined && envelope.kind === undefined && envelope.meta === undefined)) {
    const raw = typeof data === 'string' ? utf8Encoder.encode(data) : data
    return bytesHex(raw)
  }
  const env: Record<string, unknown> = { _samp: 1 }
  if (typeof data === 'string') env.text = data
  else env.dataHex = bytesHex(data)
  if (envelope.replyTo !== undefined) env.replyTo = toHex(envelope.replyTo, 32, 'replyTo')
  if (envelope.kind !== undefined) env.kind = String(envelope.kind)
  if (envelope.meta !== undefined) env.meta = envelope.meta
  return bytesHex(utf8Encoder.encode(JSON.stringify(env)))
}

function parseEnvelope(bytes: Uint8Array): {
  data: Uint8Array
  text: string | null
  replyTo?: string
  kind?: string
  meta?: Record<string, unknown>
} {
  const decoded = decodeUtf8(bytes)
  if (decoded === null) return { data: bytes, text: null }
  if (decoded.startsWith('{')) {
    try {
      const obj = JSON.parse(decoded) as Record<string, unknown>
      if (obj && typeof obj === 'object' && !Array.isArray(obj) && obj._samp === 1) {
        let payload = new Uint8Array(0)
        let text: string | null = null
        if (typeof obj.text === 'string') {
          text = obj.text
          payload = utf8Encoder.encode(obj.text)
        } else if (typeof obj.dataHex === 'string') {
          try {
            payload = hexBytes(obj.dataHex)
            text = decodeUtf8(payload)
          } catch {
            return { data: bytes, text: decoded }
          }
        }
        return {
          data: payload,
          text,
          ...(typeof obj.replyTo === 'string' ? { replyTo: obj.replyTo } : {}),
          ...(typeof obj.kind === 'string' ? { kind: obj.kind } : {}),
          ...(obj.meta && typeof obj.meta === 'object' && !Array.isArray(obj.meta)
            ? { meta: obj.meta as Record<string, unknown> }
            : {}),
        }
      }
    } catch {
      // plain UTF-8 message starting with '{'
    }
  }
  return { data: bytes, text: decoded }
}

const MAX_FEED_SCOPES = 512
const MAX_FEED_TOTAL_SCOPES = 1_024
const MAX_FEED_QUEUE = 4_096
const MAX_REPLAY_PAGES = 20
const SIGNER_CACHE_TTL_MS = 60_000
const RECONNECT_OVERLAP_MS = 120_000

function rpcErrorCode(err: unknown): number | undefined {
  if (err && typeof err === 'object' && typeof (err as { code?: unknown }).code === 'number') {
    return (err as { code: number }).code
  }
  return undefined
}

function isPermanentStreamError(err: unknown): boolean {
  const msg = err instanceof Error ? err.message : ''
  const code = rpcErrorCode(err)
  const permanentRpc =
    (code !== undefined && [-32700, -32600, -32601, -32602, -32603].includes(code))
    || /method not found|invalid params|invalid request|not supported/i.test(msg)
  return (
    permanentRpc
    || err instanceof MessagingError
    || err instanceof TypeError
    || err instanceof RangeError
    || err instanceof ReferenceError
    || msg === 'transport closed'
  )
}

function scopeKey(scope: MessagingScope): string {
  if (scope.kind === 'public') return `p:${scope.space}:${scope.channelId}`
  if (scope.kind === 'moderation') return `m:${scope.space}`
  return `r:${scope.topic}`
}

function assignStableChunks(
  buckets: Map<number, Map<string, MessagingScope>>,
  desired: Map<string, MessagingScope>,
  nextBucketId: { value: number },
  size = MAX_FEED_SCOPES,
): Map<number, Map<string, MessagingScope>> {
  const next = new Map<number, Map<string, MessagingScope>>()
  const placed = new Set<string>()
  for (const [id, bucket] of buckets.entries()) {
    const kept = new Map<string, MessagingScope>()
    for (const [k, sc] of bucket.entries()) {
      if (desired.has(k)) {
        kept.set(k, sc)
        placed.add(k)
      }
    }
    if (kept.size > 0) next.set(id, kept)
  }
  for (const [k, sc] of desired.entries()) {
    if (placed.has(k)) continue
    let target: Map<string, MessagingScope> | undefined
    for (const bucket of next.values()) {
      if (bucket.size < size) {
        target = bucket
        break
      }
    }
    if (!target) {
      target = new Map()
      next.set(nextBucketId.value++, target)
    }
    target.set(k, sc)
  }
  return next
}

function sleep(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) return reject(new Error('aborted'))
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort)
      resolve()
    }, ms)
    const onAbort = () => {
      clearTimeout(timer)
      reject(new Error('aborted'))
    }
    signal?.addEventListener('abort', onAbort, { once: true })
  })
}

function decodeUtf8(bytes: Uint8Array): string | null {
  try {
    return utf8Decoder.decode(bytes)
  } catch {
    return null
  }
}

function accountHex(account: MessagingBytesLike, codec: MessagingCodecAdapter): string {
  if (account instanceof Uint8Array) return toHex(account, 32, 'account')
  if (typeof account !== 'string') {
    throw new MessagingError('account must be an SS58 string, 32-byte hex string, or Uint8Array', 'type')
  }
  const s = account.trim()
  if (/^(0x)?[0-9a-fA-F]{64}$/.test(s)) return toHex(s, 32, 'account')
  return bytesHex(codec.publicKeyFromSs58(s))
}

function accountSs58(account: MessagingBytesLike, codec: MessagingCodecAdapter): string {
  return codec.ss58FromPublic(hexBytes(accountHex(account, codec)), 42)
}

function normalizeAuthors(
  authors: MessagingBytesLike | MessagingBytesLike[],
  codec: MessagingCodecAdapter,
): string[] {
  const list = Array.isArray(authors) ? authors : [authors]
  return list.map(a => accountHex(a, codec))
}

function pageFields(options: {
  since?: number
  until?: number
  cursor?: [number, MessagingBytesLike]
  limit?: number
}): { since?: number; before?: [number, string]; limit?: number } {
  const out: { since?: number; before?: [number, string]; limit?: number } = {}
  if (options.since !== undefined) out.since = Math.trunc(options.since)
  if (options.cursor !== undefined) {
    out.before = [Math.trunc(options.cursor[0]), toHex(options.cursor[1], 32, 'cursor')]
  } else if (options.until !== undefined) {
    out.before = [Math.trunc(options.until), `0x${'ff'.repeat(32)}`]
  }
  if (options.limit !== undefined) out.limit = Math.trunc(options.limit)
  return out
}

export function scopePublic(spaceId: MessagingBytesLike, channelId = 0): MessagingScope {
  return { kind: 'public', space: toHex(spaceId, 32, 'spaceId'), channelId: channelIdU16(channelId) }
}

export function scopeModeration(spaceId: MessagingBytesLike): MessagingScope {
  return { kind: 'moderation', space: toHex(spaceId, 32, 'spaceId') }
}

export function scopePrivate(topic: MessagingBytesLike): MessagingScope {
  return { kind: 'private', topic: toHex(topic, 32, 'topic') }
}

export function filterIds(ids: MessagingBytesLike[]): MessagingFilter {
  return { type: 'ids', ids: ids.map(h => toHex(h, 32, 'statementId')) }
}

function parseSubmitResult(raw: unknown): StatementSubmitResult {
  if (typeof raw === 'string') return { status: raw, ok: raw === 'new' || raw === 'known' }
  if (raw && typeof raw === 'object') {
    const obj = raw as { status?: string; reason?: string }
    const status = String(obj.status ?? 'unknown')
    return { status, reason: obj.reason, ok: status === 'new' || status === 'known' }
  }
  throw new MessagingError(`unexpected statement_submit response: ${String(raw)}`)
}

function parseStatementPage(raw: unknown): StatementPage {
  const obj = (raw ?? {}) as { statements?: unknown[]; nextCursor?: [number, string] | null; truncated?: boolean }
  const nc = Array.isArray(obj.nextCursor) && obj.nextCursor.length === 2
    ? ([Number(obj.nextCursor[0]), String(obj.nextCursor[1])] as [number, string])
    : null
  return {
    statements: Array.isArray(obj.statements) ? obj.statements.map(String) : [],
    nextCursor: nc,
    truncated: Boolean(obj.truncated),
  }
}

function parseStatementStatus(raw: unknown): StatementStatus {
  const obj = (raw ?? {}) as Record<string, any>
  const acc = obj.account && typeof obj.account === 'object' ? obj.account : null
  return {
    archive: Boolean(obj.archive),
    retentionMs: Number(obj.retentionMs ?? 0),
    maxStoreBytes: Number(obj.maxStoreBytes ?? 0),
    globalBytes: Number(obj.globalBytes ?? 0),
    diskHorizonMs: Number(obj.diskHorizonMs ?? 0),
    caughtUp: Boolean(obj.caughtUp),
    account: acc
      ? {
          usedBytes: Number(acc.usedBytes ?? 0),
          budgetBytes: Number(acc.budgetBytes ?? 0),
          remainingBytes: Number(acc.remainingBytes ?? 0),
          tokenBucketBytes: Number(acc.tokenBucketBytes ?? 0),
        }
      : null,
  }
}

function parseStatementEvent(raw: unknown): StatementEvent {
  if (raw && typeof raw === 'object') {
    const obj = raw as Record<string, unknown>
    if ('page' in obj) return { kind: 'page', page: parseStatementPage(obj.page) }
    if ('caughtUp' in obj) return { kind: 'caughtUp', caughtUp: Boolean(obj.caughtUp) }
    if ('statement' in obj) return { kind: 'statement', statement: String(obj.statement) }
  }
  throw new MessagingError(`unexpected statement_subscribe event: ${String(raw)}`)
}

async function* rpcEventStream(
  client: MessagingHostClient,
  filter: MessagingFilter,
  signal?: AbortSignal,
): AsyncGenerator<StatementEvent> {
  if (signal?.aborted) return
  const sub = await client.transport.subscribe('statement_subscribe', [filter], 'statement_unsubscribe', {
    signal,
    resubscribe: false,
  })
  const onAbort = () => {
    void sub.unsubscribe().catch(() => {})
  }
  signal?.addEventListener('abort', onAbort, { once: true })
  try {
    for await (const raw of sub) {
      if (signal?.aborted) return
      yield parseStatementEvent(raw)
    }
  } finally {
    signal?.removeEventListener('abort', onAbort)
    await sub.unsubscribe().catch(() => {})
  }
}

export class MessagingClient {
  private cachedGenesis: string | null = null
  private lastTimeMs = 0

  constructor(
    private readonly client: MessagingHostClient,
    private readonly codec: MessagingCodecAdapter,
  ) {}

  private nextTimeMs(timeMs?: number): number {
    if (timeMs !== undefined) return timeMs
    const t = Math.max(Date.now(), this.lastTimeMs + 1)
    this.lastTimeMs = t
    return t
  }

  filterScopes(
    scopes: MessagingScope[],
    options: {
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      until?: number
      cursor?: [number, MessagingBytesLike]
      limit?: number
    } = {},
  ): MessagingFilter {
    const flt: MessagingFilter = { type: 'scopes', scopes: [...scopes], ...pageFields(options) }
    if (options.authors !== undefined) flt.authors = normalizeAuthors(options.authors, this.codec)
    return flt
  }

  filterAuthors(
    authors: MessagingBytesLike | MessagingBytesLike[],
    options: {
      since?: number
      until?: number
      cursor?: [number, MessagingBytesLike]
      limit?: number
    } = {},
  ): MessagingFilter {
    return { type: 'authors', authors: normalizeAuthors(authors, this.codec), ...pageFields(options) }
  }

  async genesisHash(): Promise<string> {
    if (!this.cachedGenesis) {
      this.cachedGenesis = toHex(await this.client.genesisHash(), 32, 'genesis')
    }
    return this.cachedGenesis
  }

  // --- Chain reads & proxy encryption-key resolution ------------------------

  async spaces(): Promise<MessagingSpaceInfo[]> {
    const raw = (await this.client.runtime(['MessagingRuntimeApi', 'messaging_spaces'], [])) as any[]
    return (raw ?? []).map(sp => ({
      netuid: sp.netuid == null ? null : Number(sp.netuid),
      id: toHex(sp.id, 32, 'spaceId'),
      owner: sp.owner == null ? null : accountSs58(sp.owner, this.codec),
      channels: (sp.channels ?? []).map((ch: any) => ({
        id: Number(ch.id),
        name: typeof ch.name === 'string' ? ch.name : (decodeUtf8(new Uint8Array(ch.name ?? [])) ?? ''),
        post: ch.post,
      })),
      moderators: (sp.moderators ?? []).map((m: any) => accountSs58(m, this.codec)),
    }))
  }

  async canSign(author: MessagingBytesLike, signer: MessagingBytesLike): Promise<boolean> {
    const a = accountHex(author, this.codec)
    const s = accountHex(signer, this.codec)
    if (a === s) return true
    return Boolean(
      await this.client.runtime(['MessagingRuntimeApi', 'messaging_can_sign'], [
        accountSs58(a, this.codec),
        accountSs58(s, this.codec),
      ]),
    )
  }

  async budget(account: MessagingBytesLike): Promise<number> {
    return Number(
      await this.client.runtime(['MessagingRuntimeApi', 'messaging_budget'], [accountSs58(account, this.codec)]),
    )
  }

  async canPost(account: MessagingBytesLike, space: MessagingSpaceRef = null, channelId = 0): Promise<boolean> {
    let netuid: number | null
    if (space === null || typeof space === 'number') {
      netuid = space
    } else if (typeof space === 'object' && !(space instanceof Uint8Array) && 'netuid' in space && space.netuid !== undefined) {
      netuid = space.netuid
    } else {
      const spaceHex = await this.resolveSpaceId(space)
      const match = (await this.spaces()).find(s => s.id === spaceHex)
      if (!match) return false
      netuid = match.netuid
    }
    return Boolean(
      await this.client.runtime(['MessagingRuntimeApi', 'messaging_can_post'], [
        accountSs58(account, this.codec),
        netuid,
        channelIdU16(channelId),
      ]),
    )
  }

  async resolveEncryptionKey(account: MessagingBytesLike): Promise<string> {
    const accHex = accountHex(account, this.codec)
    const raw = (await this.client.query('Proxy', 'Proxies', [accountSs58(accHex, this.codec)])) as any
    const rows = Array.isArray(raw) ? raw[0] : null
    if (Array.isArray(rows)) {
      for (const entry of rows) {
        if (!entry || typeof entry !== 'object') continue
        const ptype = typeof entry.proxy_type === 'string'
          ? entry.proxy_type
          : (entry.proxy_type && typeof entry.proxy_type === 'object' ? Object.keys(entry.proxy_type)[0] : null)
        if (ptype === 'Messaging' && Number(entry.delay ?? 0) === 0 && entry.delegate != null) {
          return accountHex(String(entry.delegate), this.codec)
        }
      }
    }
    return accHex
  }

  // --- Low-level statement store RPC ----------------------------------------

  async submitStatement(raw: MessagingBytesLike): Promise<StatementSubmitResult> {
    return parseSubmitResult(await this.client.rpc('statement_submit', [toHex(raw)]))
  }

  async readStatements(filter: MessagingFilter): Promise<StatementPage> {
    return parseStatementPage(await this.client.rpc('statement_read', [filter]))
  }

  async status(account?: MessagingBytesLike | null): Promise<StatementStatus> {
    const param = account != null ? accountHex(account, this.codec) : null
    return parseStatementStatus(await this.client.rpc('statement_status', [param]))
  }

  subscribeStatements(
    filter: MessagingFilter,
    options: { signal?: AbortSignal } = {},
  ): AsyncGenerator<StatementEvent> {
    return rpcEventStream(this.client, filter, options.signal)
  }

  async verifyStatement(raw: MessagingBytesLike): Promise<Record<string, unknown>> {
    return messagingCall('statement.verify', { genesis: await this.genesisHash(), raw: toHex(raw) })
  }

  async signRawStatement(
    signer: MessagingSigner,
    scope: MessagingScope,
    data: string | Uint8Array,
    options: { author?: MessagingBytesLike | null; channel?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean } = {},
  ): Promise<{ hash: string; raw: string }> {
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      scope,
      timeMs: this.nextTimeMs(options.timeMs),
      data: payloadHex(data),
    }
    if (options.author != null) payload.author = accountHex(options.author, this.codec)
    if (options.channel != null) payload.channel = toHex(options.channel, 32, 'channel')
    return messagingCall('statement.sign_raw', payload, signer, options.useHotkey ?? false)
  }

  // --- Internal helpers -----------------------------------------------------

  private async resolveSpaceId(space: MessagingSpaceRef): Promise<string> {
    if (space && typeof space === 'object' && !(space instanceof Uint8Array) && 'id' in space) {
      return toHex(space.id, 32, 'spaceId')
    }
    if (space === null || typeof space === 'number') {
      const match = (await this.spaces()).find(s => s.netuid === space)
      if (!match) {
        throw new MessagingError(
          `no live messaging space for ${space === null ? 'general space' : `subnet ${space}`}`,
          'unknown_space',
        )
      }
      return match.id
    }
    return toHex(space, 32, 'spaceId')
  }

  private async checkSigner(authorHex: string, signerHex: string, cache: Map<string, boolean>): Promise<boolean> {
    if (authorHex === signerHex) return true
    const key = `${authorHex}:${signerHex}`
    let ok = cache.get(key)
    if (ok === undefined) {
      ok = await this.canSign(authorHex, signerHex)
      cache.set(key, ok)
    }
    return ok
  }

  private toMessage(opened: any, extra: { spaceId?: string; channelId?: number } = {}): VerifiedMessage {
    const authorHex = String(opened.author)
    const rawData = hexBytes(String(opened.data))
    const env = parseEnvelope(rawData)
    return {
      id: String(opened.hash),
      author: accountSs58(authorHex, this.codec),
      authorHex,
      signer: String(opened.signer),
      timeMs: Number(opened.time),
      ...env,
      ...extra,
    }
  }

  private async *streamMessages(
    filter: MessagingFilter,
    openBatch: (raws: string[], cache: Map<string, boolean>) => Promise<VerifiedMessage[]>,
    signal?: AbortSignal,
    reconnect = true,
    onError?: (error: Error, retrying: boolean) => void,
  ): AsyncGenerator<LiveMessageEvent> {
    const cache = new Map<string, boolean>()
    const seen = new Set<string>()
    const seenOrder: string[] = []
    let lastTimeMs: number | undefined = filter.type === 'ids' ? undefined : filter.since
    let backoffMs = 500
    let attempt = 0

    const remember = (msg: VerifiedMessage): boolean => {
      if (seen.has(msg.id)) return false
      seen.add(msg.id)
      seenOrder.push(msg.id)
      if (seenOrder.length > 2048) {
        const oldest = seenOrder.shift()
        if (oldest !== undefined) seen.delete(oldest)
      }
      const bounded = Math.min(msg.timeMs, Date.now())
      if (lastTimeMs === undefined || bounded > lastTimeMs) lastTimeMs = bounded
      return true
    }

    while (!signal?.aborted) {
      const curFilter: MessagingFilter =
        attempt > 0 && filter.type !== 'ids' && lastTimeMs !== undefined
          ? { ...filter, since: Math.max(0, lastTimeMs - 60_000) }
          : filter
      try {
        for await (const ev of this.subscribeStatements(curFilter, { signal })) {
          backoffMs = 500
          if (ev.kind === 'page') {
            const messages = (await openBatch(ev.page.statements, cache)).filter(remember)
            if (attempt === 0 || ev.page.truncated) {
              yield {
                kind: 'page',
                page: { messages, nextCursor: ev.page.nextCursor, truncated: ev.page.truncated },
              }
            } else {
              for (const message of [...messages].reverse()) {
                yield { kind: 'message', message }
              }
            }
          } else if (ev.kind === 'caughtUp') {
            yield ev
          } else {
            for (const message of await openBatch([ev.statement], cache)) {
              if (remember(message)) yield { kind: 'message', message }
            }
          }
        }
        return
      } catch (err) {
        if (signal?.aborted) return
        const error = err instanceof Error ? err : new Error(String(err))
        const retrying = reconnect && !isPermanentStreamError(err)
        onError?.(error, retrying)
        if (!retrying) {
          throw err
        }
        attempt += 1
        try {
          await sleep(backoffMs, signal)
        } catch {
          return
        }
        backoffMs = Math.min(backoffMs * 2, 10_000)
      }
    }
  }

  private async openPublicBatch(
    raws: string[],
    genesis: string,
    cache: Map<string, boolean>,
    expected: { space?: string; channels?: Set<number> } = {},
  ): Promise<VerifiedMessage[]> {
    const out: VerifiedMessage[] = []
    for (const raw of raws) {
      let ver: any
      try {
        ver = messagingCall('statement.verify', { genesis, raw })
      } catch (err) {
        if (err instanceof MessagingError) continue
        throw err
      }
      const scope = ver.scope as { kind?: string; space?: string; channelId?: number } | undefined
      if (!scope || scope.kind !== 'public' || ver.channel != null || !scope.space || scope.channelId == null) {
        continue
      }
      const sp = String(scope.space)
      const ch = Math.trunc(Number(scope.channelId))
      if (expected.space != null && sp !== expected.space) continue
      if (expected.channels != null && !expected.channels.has(ch)) continue
      if (!(await this.checkSigner(String(ver.author), String(ver.signer), cache))) continue
      out.push(this.toMessage(ver, { spaceId: sp, channelId: ch }))
    }
    return out
  }

  private async resolvePublicChannels(
    space: MessagingSpaceRef,
    channelId: number | null | undefined,
    channels?: number[],
  ): Promise<{ spaceHex: string; chIds: number[] }> {
    const spaceHex = await this.resolveSpaceId(space)
    if (channels != null) return { spaceHex, chIds: [...new Set(channels.map(channelIdU16))] }
    if (channelId !== null && channelId !== undefined) return { spaceHex, chIds: [channelIdU16(channelId)] }
    const match = (await this.spaces()).find(s => s.id === spaceHex)
    return { spaceHex, chIds: match ? match.channels.map(c => c.id) : [] }
  }

  // --- Public channels ------------------------------------------------------

  async sendPublic(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    data: string | Uint8Array,
    options: {
      channelId?: number
      replyTo?: MessagingBytesLike
      kind?: string
      meta?: Record<string, unknown>
      author?: MessagingBytesLike | null
      timeMs?: number
      useHotkey?: boolean
      check?: boolean
    } = {},
  ): Promise<SentStatement> {
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      space: await this.resolveSpaceId(space),
      channelId: channelIdU16(options.channelId ?? 0),
      timeMs: this.nextTimeMs(options.timeMs),
      data: payloadHex(data, options),
    }
    if (options.author != null) payload.author = accountHex(options.author, this.codec)
    const built = messagingCall<{ hash: string; raw: string }>('public.build_message', payload, signer, options.useHotkey ?? false)
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  async readPublic(
    space: MessagingSpaceRef = null,
    options: {
      channelId?: number | null
      channels?: number[]
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      until?: number
      cursor?: [number, MessagingBytesLike]
      limit?: number
    } = {},
  ): Promise<MessagePage> {
    const { spaceHex, chIds } = await this.resolvePublicChannels(
      space,
      options.channelId === undefined ? 0 : options.channelId,
      options.channels,
    )
    if (chIds.length === 0) return { messages: [], nextCursor: null, truncated: false }
    const page = await this.readStatements(
      this.filterScopes(chIds.map(id => scopePublic(spaceHex, id)), options),
    )
    const messages = await this.openPublicBatch(page.statements, await this.genesisHash(), new Map(), {
      space: spaceHex,
      channels: new Set(chIds),
    })
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *subscribePublic(
    space: MessagingSpaceRef = null,
    options: {
      channelId?: number | null
      channels?: number[]
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      limit?: number
      signal?: AbortSignal
      reconnect?: boolean
      onError?: (error: Error, retrying: boolean) => void
    } = {},
  ): AsyncGenerator<LiveMessageEvent> {
    const { spaceHex, chIds } = await this.resolvePublicChannels(
      space,
      options.channelId === undefined ? 0 : options.channelId,
      options.channels,
    )
    if (chIds.length === 0) return
    const genesis = await this.genesisHash()
    const chSet = new Set(chIds)
    yield* this.streamMessages(
      this.filterScopes(chIds.map(id => scopePublic(spaceHex, id)), options),
      (raws, c) => this.openPublicBatch(raws, genesis, c, { space: spaceHex, channels: chSet }),
      options.signal,
      options.reconnect ?? true,
      options.onError,
    )
  }

  async readByAuthor(
    authors: MessagingBytesLike | MessagingBytesLike[],
    options: { since?: number; until?: number; cursor?: [number, MessagingBytesLike]; limit?: number } = {},
  ): Promise<MessagePage> {
    const page = await this.readStatements(this.filterAuthors(authors, options))
    const messages = await this.openPublicBatch(page.statements, await this.genesisHash(), new Map())
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *subscribeByAuthor(
    authors: MessagingBytesLike | MessagingBytesLike[],
    options: {
      since?: number
      limit?: number
      signal?: AbortSignal
      reconnect?: boolean
      onError?: (error: Error, retrying: boolean) => void
    } = {},
  ): AsyncGenerator<LiveMessageEvent> {
    const genesis = await this.genesisHash()
    yield* this.streamMessages(
      this.filterAuthors(authors, options),
      (raws, c) => this.openPublicBatch(raws, genesis, c),
      options.signal,
      options.reconnect ?? true,
      options.onError,
    )
  }

  // --- Moderation -----------------------------------------------------------

  private async sendMod(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    action: ModAction,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      space: await this.resolveSpaceId(space),
      timeMs: this.nextTimeMs(options.timeMs),
      action,
    }
    if (options.author != null) payload.moderator = accountHex(options.author, this.codec)
    const built = messagingCall<{ hash: string; raw: string }>('public.build_mod_action', payload, signer, options.useHotkey ?? false)
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  removeMessage(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    targetId: MessagingBytesLike,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    return this.sendMod(signer, space, { kind: 'remove', target: toHex(targetId, 32, 'targetId') }, options)
  }

  ban(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    account: MessagingBytesLike,
    options: { active?: boolean; author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    if (typeof options !== 'object' || options === null) {
      throw new MessagingError('ban options must be an object (e.g. { active: false } to unban)', 'type')
    }
    return this.sendMod(
      signer,
      space,
      { kind: 'ban', account: accountHex(account, this.codec), active: options.active ?? true },
      options,
    )
  }

  private async openModBatch(
    raws: string[],
    genesis: string,
    spaceHex: string,
    cache: Map<string, boolean>,
  ): Promise<VerifiedModAction[]> {
    const out: VerifiedModAction[] = []
    for (const raw of raws) {
      let opened: any
      try {
        opened = messagingCall('public.open_mod_action', { genesis, raw, space: spaceHex })
      } catch (err) {
        if (err instanceof MessagingError) continue
        throw err
      }
      if (!(await this.checkSigner(String(opened.author), String(opened.signer), cache))) continue
      const action: ModAction = opened.action.kind === 'ban'
        ? { kind: 'ban', account: accountSs58(opened.action.account, this.codec), active: Boolean(opened.action.active) }
        : { kind: 'remove', target: String(opened.action.target) }
      out.push({
        id: String(opened.hash),
        author: accountSs58(opened.author, this.codec),
        authorHex: String(opened.author),
        signer: String(opened.signer),
        timeMs: Number(opened.time),
        action,
      })
    }
    return out
  }

  async readModeration(
    space: MessagingSpaceRef = null,
    options: { since?: number; until?: number; cursor?: [number, MessagingBytesLike]; limit?: number } = {},
  ): Promise<VerifiedModAction[]> {
    const spaceHex = await this.resolveSpaceId(space)
    const page = await this.readStatements(this.filterScopes([scopeModeration(spaceHex)], options))
    return this.openModBatch(page.statements, await this.genesisHash(), spaceHex, new Map())
  }

  async activeBans(space: MessagingSpaceRef = null, options: { limit?: number } = {}): Promise<string[]> {
    const maxActions = options.limit ?? 500
    const spaceHex = await this.resolveSpaceId(space)
    const genesis = await this.genesisHash()
    const cache = new Map<string, boolean>()
    const banned = new Set<string>()
    let cursor: [number, string] | undefined
    let seen = 0
    while (seen < maxActions) {
      const page = await this.readStatements(
        this.filterScopes([scopeModeration(spaceHex)], { cursor, limit: Math.min(maxActions - seen, 500) }),
      )
      for (const item of await this.openModBatch(page.statements, genesis, spaceHex, cache)) {
        seen += 1
        if (item.action.kind === 'ban' && item.action.active) banned.add(item.action.account)
      }
      if (!page.truncated || !page.nextCursor || (cursor && page.nextCursor[0] === cursor[0] && page.nextCursor[1] === cursor[1])) {
        break
      }
      cursor = page.nextCursor
    }
    return [...banned].sort()
  }

  // --- Universal direct messages --------------------------------------------

  async sendDm(
    signer: MessagingSigner,
    recipient: MessagingBytesLike,
    data: string | Uint8Array,
    options: {
      replyTo?: MessagingBytesLike
      kind?: string
      meta?: Record<string, unknown>
      author?: MessagingBytesLike | null
      timeMs?: number
      useHotkey?: boolean
      check?: boolean
    } = {},
  ): Promise<SentStatement> {
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      recipient: await this.resolveEncryptionKey(recipient),
      timeMs: this.nextTimeMs(options.timeMs),
      data: payloadHex(data, options),
    }
    if (options.author != null) payload.author = accountHex(options.author, this.codec)
    const built = messagingCall<{ hash: string; raw: string }>('dm.build_message', payload, signer, options.useHotkey ?? false)
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  private async openDmBatch(
    raws: string[],
    genesis: string,
    kp: MessagingKeypairLike,
    cache: Map<string, boolean>,
    outgoingRecipients: string[] = [],
    expectedIncomingAuthor: string | null = null,
    expectedOutgoingAuthor: string | null = null,
  ): Promise<VerifiedMessage[]> {
    const mePub = accountHex(kp.ss58Address, this.codec)
    const out: VerifiedMessage[] = []
    for (const raw of raws) {
      let opened: any = null
      let fromIncoming = false
      try {
        opened = messagingCall('dm.open_message', { genesis, raw }, kp)
        fromIncoming = true
      } catch (err) {
        if (!(err instanceof MessagingError)) throw err
        for (const recip of outgoingRecipients) {
          try {
            const cand = messagingCall<any>('dm.open_message', { genesis, raw, recipient: recip }, kp)
            if (String(cand.signer) === mePub) {
              opened = cand
              break
            }
          } catch (e2) {
            if (!(e2 instanceof MessagingError)) throw e2
          }
        }
      }
      if (!opened) continue
      const authorHex = String(opened.author)
      if (fromIncoming && expectedIncomingAuthor !== null && authorHex !== expectedIncomingAuthor) continue
      if (!fromIncoming && expectedOutgoingAuthor !== null && authorHex !== expectedOutgoingAuthor) continue
      if (!(await this.checkSigner(authorHex, String(opened.signer), cache))) continue
      out.push(this.toMessage(opened))
    }
    return out
  }

  private async dmFilter(
    kp: MessagingKeypairLike,
    peer?: MessagingBytesLike,
    author?: MessagingBytesLike | null,
  ): Promise<{
    genesis: string
    scopes: MessagingScope[]
    authors?: string[]
    outgoingRecipients: string[]
    expectedIncomingAuthor: string | null
    expectedOutgoingAuthor: string | null
  }> {
    const genesis = await this.genesisHash()
    const mePub = accountHex(kp.ss58Address, this.codec)
    const myTopic = messagingCall<{ topic: string }>('derive.dm_topic', { genesis, recipient: mePub }).topic
    if (peer == null) {
      return {
        genesis,
        scopes: [scopePrivate(myTopic)],
        outgoingRecipients: [],
        expectedIncomingAuthor: null,
        expectedOutgoingAuthor: null,
      }
    }
    const meAuthor = author != null ? accountHex(author, this.codec) : mePub
    const peerHex = accountHex(peer, this.codec)
    const peerTarget = await this.resolveEncryptionKey(peerHex)
    const peerTopic = messagingCall<{ topic: string }>('derive.dm_topic', { genesis, recipient: peerTarget }).topic
    const scopes = [scopePrivate(myTopic)]
    if (peerTopic !== myTopic) scopes.push(scopePrivate(peerTopic))
    return {
      genesis,
      scopes,
      authors: [...new Set([meAuthor, peerHex])],
      outgoingRecipients: [peerTarget],
      expectedIncomingAuthor: peerHex,
      expectedOutgoingAuthor: meAuthor,
    }
  }

  async readInbox(
    signer: MessagingSigner,
    options: { since?: number; until?: number; cursor?: [number, MessagingBytesLike]; limit?: number; useHotkey?: boolean } = {},
  ): Promise<MessagePage> {
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const { genesis, scopes } = await this.dmFilter(kp)
    const page = await this.readStatements(this.filterScopes(scopes, options))
    const messages = await this.openDmBatch(page.statements, genesis, kp, new Map())
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *subscribeInbox(
    signer: MessagingSigner,
    options: {
      since?: number
      limit?: number
      useHotkey?: boolean
      signal?: AbortSignal
      reconnect?: boolean
      onError?: (error: Error, retrying: boolean) => void
    } = {},
  ): AsyncGenerator<LiveMessageEvent> {
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const { genesis, scopes } = await this.dmFilter(kp)
    yield* this.streamMessages(
      this.filterScopes(scopes, options),
      (raws, c) => this.openDmBatch(raws, genesis, kp, c),
      options.signal,
      options.reconnect ?? true,
      options.onError,
    )
  }

  async readDm(
    signer: MessagingSigner,
    peer: MessagingBytesLike,
    options: { author?: MessagingBytesLike | null; since?: number; until?: number; cursor?: [number, MessagingBytesLike]; limit?: number; useHotkey?: boolean } = {},
  ): Promise<MessagePage> {
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const { genesis, scopes, authors, outgoingRecipients, expectedIncomingAuthor, expectedOutgoingAuthor } =
      await this.dmFilter(kp, peer, options.author)
    const page = await this.readStatements(this.filterScopes(scopes, { ...options, authors }))
    const messages = await this.openDmBatch(
      page.statements,
      genesis,
      kp,
      new Map(),
      outgoingRecipients,
      expectedIncomingAuthor,
      expectedOutgoingAuthor,
    )
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *subscribeDm(
    signer: MessagingSigner,
    peer: MessagingBytesLike,
    options: {
      author?: MessagingBytesLike | null
      since?: number
      limit?: number
      useHotkey?: boolean
      signal?: AbortSignal
      reconnect?: boolean
      onError?: (error: Error, retrying: boolean) => void
    } = {},
  ): AsyncGenerator<LiveMessageEvent> {
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const { genesis, scopes, authors, outgoingRecipients, expectedIncomingAuthor, expectedOutgoingAuthor } =
      await this.dmFilter(kp, peer, options.author)
    yield* this.streamMessages(
      this.filterScopes(scopes, { ...options, authors }),
      (raws, c) =>
        this.openDmBatch(raws, genesis, kp, c, outgoingRecipients, expectedIncomingAuthor, expectedOutgoingAuthor),
      options.signal,
      options.reconnect ?? true,
      options.onError,
    )
  }

  // --- Symmetric-key encrypted private groups -------------------------------

  async createGroup(): Promise<GroupInfo> {
    return messagingCall<GroupInfo>('group.create', { genesis: await this.genesisHash() })
  }

  async groupTopic(groupKey: MessagingGroupRef): Promise<string> {
    return messagingCall<{ topic: string }>('group.topic', {
      genesis: await this.genesisHash(),
      groupKey: groupKeyHex(groupKey),
    }).topic
  }

  async inviteGroup(
    signer: MessagingSigner,
    recipient: MessagingBytesLike,
    groupKey: MessagingGroupRef,
    options: { name?: string; author?: MessagingBytesLike | null; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    const body: Record<string, string> = { type: 'group_invite', groupKey: groupKeyHex(groupKey) }
    if (options.name !== undefined) body.name = options.name
    return this.sendDm(signer, recipient, JSON.stringify(body), options)
  }

  async sendGroup(
    signer: MessagingSigner,
    groupKey: MessagingGroupRef,
    data: string | Uint8Array,
    options: {
      replyTo?: MessagingBytesLike
      kind?: string
      meta?: Record<string, unknown>
      author?: MessagingBytesLike | null
      timeMs?: number
      useHotkey?: boolean
      check?: boolean
    } = {},
  ): Promise<SentStatement> {
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      groupKey: groupKeyHex(groupKey),
      timeMs: this.nextTimeMs(options.timeMs),
      data: payloadHex(data, options),
    }
    if (options.author != null) payload.author = accountHex(options.author, this.codec)
    const built = messagingCall<{ hash: string; raw: string }>('group.build_message', payload, signer, options.useHotkey ?? false)
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  private async openGroupBatch(
    raws: string[],
    genesis: string,
    keyHex: string,
    cache: Map<string, boolean>,
  ): Promise<VerifiedMessage[]> {
    const out: VerifiedMessage[] = []
    for (const raw of raws) {
      let opened: any
      try {
        opened = messagingCall('group.open_message', { genesis, groupKey: keyHex, raw })
      } catch (err) {
        if (err instanceof MessagingError) continue
        throw err
      }
      if (!(await this.checkSigner(String(opened.author), String(opened.signer), cache))) continue
      out.push(this.toMessage(opened))
    }
    return out
  }

  async readGroup(
    groupKey: MessagingGroupRef,
    options: {
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      until?: number
      cursor?: [number, MessagingBytesLike]
      limit?: number
    } = {},
  ): Promise<MessagePage> {
    const genesis = await this.genesisHash()
    const keyHex = groupKeyHex(groupKey)
    const topic = await this.groupTopic(keyHex)
    const page = await this.readStatements(this.filterScopes([scopePrivate(topic)], options))
    const messages = await this.openGroupBatch(page.statements, genesis, keyHex, new Map())
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *subscribeGroup(
    groupKey: MessagingGroupRef,
    options: {
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      limit?: number
      signal?: AbortSignal
      reconnect?: boolean
      onError?: (error: Error, retrying: boolean) => void
    } = {},
  ): AsyncGenerator<LiveMessageEvent> {
    const genesis = await this.genesisHash()
    const keyHex = groupKeyHex(groupKey)
    const topic = await this.groupTopic(keyHex)
    yield* this.streamMessages(
      this.filterScopes([scopePrivate(topic)], options),
      (raws, c) => this.openGroupBatch(raws, genesis, keyHex, c),
      options.signal,
      options.reconnect ?? true,
      options.onError,
    )
  }

  // --- Multiplexed live feed ------------------------------------------------

  async openFeed(targets: FeedTarget[] = [], options: FeedOptions = {}): Promise<MessagingFeed> {
    const genesis = await this.genesisHash()
    const kp = options.signer ? resolveKeypair(options.signer, options.useHotkey ?? false) : null
    const mePub = kp ? accountHex(kp.ss58Address, this.codec) : null
    const meAuthor = kp ? (options.author != null ? accountHex(options.author, this.codec) : mePub) : null
    const myTopic = mePub
      ? messagingCall<{ topic: string }>('derive.dm_topic', { genesis, recipient: mePub }).topic
      : null
    const reconnect = options.reconnect ?? true
    const openedAtMs = Date.now()
    const explicitSince = options.since !== undefined ? Math.trunc(options.since) : undefined

    type DmPeerEntry = { peerHex: string; peerSs58: string; peerTarget: string; peerTopic: string }
    type ChunkSpec = {
      sig: string
      stream: 'general' | 'outgoingDm'
      scopes: MessagingScope[]
      scopeKeys: string[]
      authors?: string[]
    }
    type FirstOutcome = 'ok' | 'limit' | 'retrying' | 'failed'
    type FeedWorker = {
      sig: string
      scopeKeys: string[]
      ac: AbortController
      caughtUp: boolean | null
      cursorMs: number
      hasMessage: boolean
      firstReady: Promise<FirstOutcome>
      firstError: Error | null
      firstLimitRefused: boolean
      releaseRetry: (() => void) | null
      done: Promise<void>
    }

    let publicTargets = new Map<string, { spaceId: string; channelId: number }>()
    let groupTargets = new Map<string, { groupKey: string; topic: string }>()
    let dmPeers = new Map<string, DmPeerEntry>()
    const outgoingByTopic = new Map<string, DmPeerEntry[]>()
    let inboxEnabled = false

    let generalChunks = new Map<number, Map<string, MessagingScope>>()
    let outgoingChunks = new Map<number, Map<string, MessagingScope>>()
    const nextChunkId = { value: 1 }

    const activeWorkers = new Map<string, FeedWorker>()
    const scopeCursorMs = new Map<string, number>()
    const signerCache = new Map<string, number>()
    const seen = new Set<string>()
    const seenOrder: string[] = []
    let lastEmittedCaughtUp: boolean | null = null

    const queue: FeedEvent[] = []
    const waiters: Array<(res: IteratorResult<FeedEvent>) => void> = []
    let closed = false
    let dead = false
    let mutationChain: Promise<void> = Promise.resolve()

    const allActiveScopes = (): MessagingScope[] => {
      const out: MessagingScope[] = []
      for (const bucket of generalChunks.values()) out.push(...bucket.values())
      for (const bucket of outgoingChunks.values()) out.push(...bucket.values())
      return out
    }

    const push = (ev: FeedEvent): void => {
      if (closed || dead) return
      const waiter = waiters.shift()
      if (waiter) {
        waiter({ value: ev, done: false })
        return
      }
      if (queue.length >= MAX_FEED_QUEUE) {
        queue.shift()
        const last = queue[queue.length - 1]
        if (!last || last.kind !== 'gap' || last.cursor !== null) {
          queue.push({ kind: 'gap', scopes: allActiveScopes(), cursor: null })
        }
        if (ev.kind === 'message') return
      }
      queue.push(ev)
    }

    const reportError = (error: Error, retrying: boolean): void => {
      if (closed || dead) return
      try {
        options.onError?.(error, retrying)
      } catch {
        // Isolate caller callback failures so the feed worker cannot hang.
      }
      push({ kind: 'error', error, retrying })
    }

    const checkFeedSigner = async (authorHex: string, signerHex: string): Promise<boolean> => {
      if (authorHex === signerHex) return true
      const key = `${authorHex}:${signerHex}`
      const now = Date.now()
      const exp = signerCache.get(key)
      if (exp !== undefined && exp > now) return true
      if (exp !== undefined) signerCache.delete(key)
      const ok = await this.canSign(authorHex, signerHex)
      if (ok) signerCache.set(key, now + SIGNER_CACHE_TTL_MS)
      return ok
    }

    const remember = (msg: VerifiedMessage): boolean => {
      if (seen.has(msg.id)) return false
      seen.add(msg.id)
      seenOrder.push(msg.id)
      if (seenOrder.length > 4096) {
        const oldest = seenOrder.shift()
        if (oldest !== undefined) seen.delete(oldest)
      }
      return true
    }

    const recordScopeTime = (conv: FeedConversation, timeMs: number): void => {
      let key: string | null = null
      if (conv.kind === 'public') key = `p:${conv.spaceId}:${conv.channelId}`
      else if (conv.kind === 'group') key = `r:${conv.topic}`
      else if (myTopic !== null) key = `r:${myTopic}`
      if (key !== null) {
        const prev = scopeCursorMs.get(key)
        if (prev === undefined || timeMs > prev) scopeCursorMs.set(key, timeMs)
      }
    }

    const emitCaughtUp = (): void => {
      if (activeWorkers.size === 0) {
        lastEmittedCaughtUp = null
        return
      }
      let allReported = true
      let allTrue = true
      for (const w of activeWorkers.values()) {
        if (w.caughtUp === null) {
          allReported = false
          break
        }
        if (!w.caughtUp) allTrue = false
      }
      if (allReported && allTrue !== lastEmittedCaughtUp) {
        lastEmittedCaughtUp = allTrue
        push({ kind: 'caughtUp', caughtUp: allTrue })
      }
    }

    const markWorkerDisconnected = (worker: FeedWorker): void => {
      worker.caughtUp = null
      if (lastEmittedCaughtUp === true) {
        lastEmittedCaughtUp = false
        push({ kind: 'caughtUp', caughtUp: false })
      }
    }

    const rebuildOutgoingIndex = (): void => {
      outgoingByTopic.clear()
      for (const entry of dmPeers.values()) {
        if (myTopic !== null && entry.peerTopic === myTopic) continue
        const list = outgoingByTopic.get(entry.peerTopic)
        if (list) list.push(entry)
        else outgoingByTopic.set(entry.peerTopic, [entry])
      }
      for (const list of outgoingByTopic.values()) {
        if (list.length > 1) {
          list.sort((a, b) => Number(b.peerHex === b.peerTarget) - Number(a.peerHex === a.peerTarget))
        }
      }
    }

    const conversationStillActive = (conv: FeedConversation): boolean => {
      if (conv.kind === 'public') return publicTargets.has(`public:${conv.spaceId}:${conv.channelId}`)
      if (conv.kind === 'group') return groupTargets.has(conv.topic)
      return inboxEnabled || dmPeers.has(conv.peerHex)
    }

    const pruneQueueForRemovedTargets = (): void => {
      for (let i = queue.length - 1; i >= 0; i--) {
        const ev = queue[i]!
        if (ev.kind === 'message' && !conversationStillActive(ev.conversation)) {
          queue.splice(i, 1)
        }
      }
    }

    const openGeneralRaw = async (raw: string): Promise<{ conversation: FeedConversation; message: VerifiedMessage; scopeKey: string } | null> => {
      let ver: any
      try {
        ver = messagingCall('statement.verify', { genesis, raw })
      } catch (err) {
        if (err instanceof MessagingError) return null
        throw err
      }
      if (ver.channel != null) return null
      const scope = ver.scope as { kind?: string; space?: string; channelId?: number; topic?: string } | undefined
      if (!scope) return null
      if (scope.kind === 'public') {
        if (!scope.space || scope.channelId == null) return null
        const sp = String(scope.space)
        const ch = Math.trunc(Number(scope.channelId))
        if (!publicTargets.has(`public:${sp}:${ch}`)) return null
        if (!(await checkFeedSigner(String(ver.author), String(ver.signer)))) return null
        return {
          conversation: { kind: 'public', spaceId: sp, channelId: ch },
          message: this.toMessage(ver, { spaceId: sp, channelId: ch }),
          scopeKey: `p:${sp}:${ch}`,
        }
      }
      if (scope.kind === 'private' && scope.topic) {
        const topic = String(scope.topic)
        const grp = groupTargets.get(topic)
        if (grp) {
          let opened: any
          try {
            opened = messagingCall('group.open_message', { genesis, groupKey: grp.groupKey, raw })
          } catch (err) {
            if (err instanceof MessagingError) return null
            throw err
          }
          if (!(await checkFeedSigner(String(opened.author), String(opened.signer)))) return null
          return {
            conversation: { kind: 'group', groupKey: grp.groupKey, topic: grp.topic },
            message: this.toMessage(opened),
            scopeKey: `r:${topic}`,
          }
        }
        if (kp && myTopic !== null && topic === myTopic && (inboxEnabled || dmPeers.size > 0)) {
          let opened: any
          try {
            opened = messagingCall('dm.open_message', { genesis, raw }, kp)
          } catch (err) {
            if (err instanceof MessagingError) return null
            throw err
          }
          const authorHex = String(opened.author)
          if (!inboxEnabled && !dmPeers.has(authorHex)) return null
          if (!(await checkFeedSigner(authorHex, String(opened.signer)))) return null
          return {
            conversation: { kind: 'dm', peer: accountSs58(authorHex, this.codec), peerHex: authorHex },
            message: this.toMessage(opened),
            scopeKey: `r:${topic}`,
          }
        }
      }
      return null
    }

    const openOutgoingRaw = async (raw: string): Promise<{ conversation: FeedConversation; message: VerifiedMessage; scopeKey: string } | null> => {
      if (!kp || !mePub || !meAuthor) return null
      let ver: any
      try {
        ver = messagingCall('statement.verify', { genesis, raw })
      } catch (err) {
        if (err instanceof MessagingError) return null
        throw err
      }
      if (ver.channel != null) return null
      const scope = ver.scope as { kind?: string; topic?: string } | undefined
      if (!scope || scope.kind !== 'private' || !scope.topic) return null
      if (String(ver.author) !== meAuthor || String(ver.signer) !== mePub) return null
      const topic = String(scope.topic)
      const entries = outgoingByTopic.get(topic)
      if (!entries || entries.length === 0) return null
      for (const entry of entries) {
        let opened: any
        try {
          opened = messagingCall('dm.open_message', { genesis, raw, recipient: entry.peerTarget }, kp)
        } catch (err) {
          if (err instanceof MessagingError) continue
          throw err
        }
        if (String(opened.author) !== meAuthor || String(opened.signer) !== mePub) continue
        if (!(await checkFeedSigner(meAuthor, mePub))) return null
        const conversation: FeedConversation =
          entries.length > 1
            ? { kind: 'dm', peer: entry.peerSs58, peerHex: entry.peerHex, ambiguousPeers: entries.map(e => e.peerSs58) }
            : { kind: 'dm', peer: entry.peerSs58, peerHex: entry.peerHex }
        return {
          conversation,
          message: this.toMessage(opened),
          scopeKey: `r:${topic}`,
        }
      }
      return null
    }

    const openRaw = (stream: 'general' | 'outgoingDm', raw: string) =>
      stream === 'general' ? openGeneralRaw(raw) : openOutgoingRaw(raw)

    const computeDesiredMaps = () => {
      const desiredGeneral = new Map<string, MessagingScope>()
      for (const { spaceId, channelId } of publicTargets.values()) {
        const sc = scopePublic(spaceId, channelId)
        desiredGeneral.set(scopeKey(sc), sc)
      }
      for (const { topic } of groupTargets.values()) {
        const sc = scopePrivate(topic)
        desiredGeneral.set(scopeKey(sc), sc)
      }
      if (myTopic !== null && (inboxEnabled || dmPeers.size > 0)) {
        const sc = scopePrivate(myTopic)
        desiredGeneral.set(scopeKey(sc), sc)
      }

      const desiredOutgoing = new Map<string, MessagingScope>()
      if (meAuthor !== null && outgoingByTopic.size > 0) {
        for (const topic of outgoingByTopic.keys()) {
          const sc = scopePrivate(topic)
          desiredOutgoing.set(scopeKey(sc), sc)
        }
      }
      return { desiredGeneral, desiredOutgoing }
    }

    const buildSpecsFromChunks = (
      gChunks: Map<number, Map<string, MessagingScope>>,
      oChunks: Map<number, Map<string, MessagingScope>>,
    ): ChunkSpec[] => {
      const specs: ChunkSpec[] = []
      for (const bucket of gChunks.values()) {
        const keys = [...bucket.keys()].sort()
        specs.push({
          sig: `A:${keys.join(',')}`,
          stream: 'general',
          scopes: [...bucket.values()],
          scopeKeys: keys,
        })
      }
      if (meAuthor !== null) {
        for (const bucket of oChunks.values()) {
          const keys = [...bucket.keys()].sort()
          specs.push({
            sig: `B:${meAuthor}:${keys.join(',')}`,
            stream: 'outgoingDm',
            scopes: [...bucket.values()],
            scopeKeys: keys,
            authors: [meAuthor],
          })
        }
      }
      return specs
    }

    const hasDesiredScopes = (): boolean => {
      const { desiredGeneral, desiredOutgoing } = computeDesiredMaps()
      return desiredGeneral.size + desiredOutgoing.size > 0
    }

    const finalizeIfAllDead = (): void => {
      if (closed || dead) return
      if (activeWorkers.size === 0 && hasDesiredScopes()) {
        dead = true
        options.signal?.removeEventListener('abort', onExternalAbort)
        while (waiters.length > 0) {
          waiters.shift()!({ value: undefined, done: true })
        }
      }
    }

    const startWorker = (
      spec: ChunkSpec,
      startCursorMs: number,
      omitInitialSince: boolean,
      deferFirstLimitError: boolean,
    ): FeedWorker => {
      const ac = new AbortController()
      let resolveFirst!: (outcome: FirstOutcome) => void
      let firstSettled = false
      const resetFirst = (): Promise<FirstOutcome> => {
        firstSettled = false
        return new Promise<FirstOutcome>(resolve => {
          resolveFirst = resolve
        })
      }
      const settleFirst = (outcome: FirstOutcome) => {
        if (!firstSettled) {
          firstSettled = true
          resolveFirst(outcome)
        }
      }

      const worker: FeedWorker = {
        sig: spec.sig,
        scopeKeys: spec.scopeKeys,
        ac,
        caughtUp: null,
        cursorMs: startCursorMs,
        hasMessage: false,
        firstReady: resetFirst(),
        firstError: null,
        firstLimitRefused: false,
        releaseRetry: null,
        done: Promise.resolve(),
      }

      const emitIfMatches = (
        opened: { conversation: FeedConversation; message: VerifiedMessage; scopeKey: string } | null,
        minTimeMs?: number,
      ): number | undefined => {
        if (!opened) return undefined
        if (minTimeMs !== undefined && opened.message.timeMs < minTimeMs) return undefined
        if (remember(opened.message)) {
          recordScopeTime(opened.conversation, opened.message.timeMs)
          push({ kind: 'message', conversation: opened.conversation, message: opened.message })
        }
        return opened.message.timeMs
      }

      worker.done = (async () => {
        let attempt = 0
        let backoffMs = 500
        let deferLimit = deferFirstLimitError

        try {
          while (!ac.signal.aborted && !closed) {
            const useSince = attempt > 0 || !omitInitialSince
            const curSince = useSince
              ? (attempt === 0
                  ? startCursorMs
                  : Math.max(0, worker.cursorMs - (worker.hasMessage ? RECONNECT_OVERLAP_MS : 60_000)))
              : undefined
            const filter: MessagingFilter = this.filterScopes(spec.scopes, {
              ...(spec.authors ? { authors: spec.authors } : {}),
              ...(curSince !== undefined ? { since: curSince, limit: 500 } : { limit: 50 }),
            })
            const clientFloorMs = curSince === undefined ? Math.max(0, startCursorMs - 60_000) : undefined

            try {
              let sawEndWithoutAbort = true
              for await (const ev of this.subscribeStatements(filter, { signal: ac.signal })) {
                if (ac.signal.aborted || closed) {
                  sawEndWithoutAbort = false
                  return
                }
                backoffMs = 500
                if (ev.kind === 'page') {
                  settleFirst('ok')
                  const raws = [...ev.page.statements]
                  let truncated = ev.page.truncated
                  let cursor: [number, string] | null = ev.page.nextCursor

                  // Keep paging until complete, below clientFloorMs, or bounded cap reached.
                  for (let extra = 0; truncated && cursor && extra < MAX_REPLAY_PAGES && !ac.signal.aborted && !closed; extra++) {
                    if (clientFloorMs !== undefined && cursor[0] < clientFloorMs) {
                      truncated = false
                      break
                    }
                    const nextPage = await this.readStatements(
                      this.filterScopes(spec.scopes, {
                        ...(spec.authors ? { authors: spec.authors } : {}),
                        ...(curSince !== undefined ? { since: curSince } : {}),
                        cursor,
                        limit: 500,
                      }),
                    )
                    if (ac.signal.aborted || closed) {
                      sawEndWithoutAbort = false
                      return
                    }
                    raws.push(...nextPage.statements)
                    truncated = nextPage.truncated
                    const nextCursor = nextPage.nextCursor
                    if (!nextCursor || (nextCursor[0] === cursor[0] && nextCursor[1] === cursor[1])) {
                      break
                    }
                    cursor = nextCursor
                  }

                  if (truncated && !(clientFloorMs !== undefined && cursor && cursor[0] < clientFloorMs)) {
                    push({ kind: 'gap', scopes: [...spec.scopes], cursor })
                  }

                  let pageMaxTime: number | undefined
                  for (let i = raws.length - 1; i >= 0; i--) {
                    if (ac.signal.aborted || closed) {
                      sawEndWithoutAbort = false
                      return
                    }
                    const opened = await openRaw(spec.stream, raws[i]!)
                    const t = emitIfMatches(opened, clientFloorMs)
                    if (t !== undefined && (pageMaxTime === undefined || t > pageMaxTime)) {
                      pageMaxTime = t
                    }
                  }
                  if (pageMaxTime !== undefined) {
                    if (!worker.hasMessage || pageMaxTime > worker.cursorMs) {
                      worker.cursorMs = pageMaxTime
                    }
                    worker.hasMessage = true
                  }
                } else if (ev.kind === 'caughtUp') {
                  worker.caughtUp = ev.caughtUp
                  emitCaughtUp()
                } else {
                  const opened = await openRaw(spec.stream, ev.statement)
                  const t = emitIfMatches(opened)
                  if (t !== undefined) {
                    if (!worker.hasMessage || t > worker.cursorMs) {
                      worker.cursorMs = t
                    }
                    worker.hasMessage = true
                  }
                }
              }
              if (sawEndWithoutAbort && !ac.signal.aborted && !closed) {
                throw new Error('statement subscription ended unexpectedly')
              }
              return
            } catch (err) {
              if (ac.signal.aborted || closed) return
              markWorkerDisconnected(worker)

              if (deferLimit && rpcErrorCode(err) === -32000) {
                deferLimit = false
                worker.firstLimitRefused = true
                const gate = new Promise<void>(resolve => {
                  worker.releaseRetry = () => {
                    worker.firstReady = resetFirst()
                    worker.releaseRetry = null
                    resolve()
                  }
                })
                settleFirst('limit')
                await gate
                if (ac.signal.aborted || closed) return
                attempt += 1
                continue
              }
              deferLimit = false
              const error = err instanceof Error ? err : new Error(String(err))
              const retrying = reconnect && !isPermanentStreamError(err)
              if (!retrying) {
                worker.firstError = error
                reportError(error, false)
                settleFirst('failed')
                return
              }
              reportError(error, true)
              settleFirst('retrying')
              attempt += 1
              try {
                await sleep(backoffMs, ac.signal)
              } catch {
                return
              }
              backoffMs = Math.min(backoffMs * 2, 10_000)
              // Refresh DM encryption keys on reconnect so rotated Messaging proxies are picked up.
              if (spec.stream === 'outgoingDm' && dmPeers.size > 0 && !ac.signal.aborted && !closed) {
                void refreshDmProxiesOnReconnect()
              }
            }
          }
        } finally {
          settleFirst('failed')
          if (activeWorkers.get(spec.sig) === worker) {
            activeWorkers.delete(spec.sig)
          }
          emitCaughtUp()
          finalizeIfAllDead()
        }
      })()

      return worker
    }

    const abortWorkers = (workers: FeedWorker[]): void => {
      for (const w of workers) {
        w.ac.abort()
        w.releaseRetry?.()
      }
    }

    const refreshDmProxiesOnReconnect = (): Promise<void> =>
      runMutation(async () => {
        if (dmPeers.size === 0) return
        let changed = false
        const entries = [...dmPeers.values()]
        const updated = await Promise.all(
          entries.map(async entry => {
            try {
              const peerTarget = await this.resolveEncryptionKey(entry.peerHex)
              const peerTopic = messagingCall<{ topic: string }>('derive.dm_topic', { genesis, recipient: peerTarget }).topic
              if (peerTarget !== entry.peerTarget || peerTopic !== entry.peerTopic) changed = true
              return { ...entry, peerTarget, peerTopic }
            } catch {
              return entry
            }
          }),
        )
        if (!changed || closed || dead) return
        for (const entry of updated) dmPeers.set(entry.peerHex, entry)
        rebuildOutgoingIndex()
        await reconcile(true, false)
      }).catch(() => undefined)

    const replayNewInboxTargets = async (addedPeerHexes: string[] | null): Promise<void> => {
      if (!kp || myTopic === null || closed || dead) return
      const floorMs = Math.max(0, Date.now() - 60_000)
      try {
        const page = await this.readStatements(
          this.filterScopes([scopePrivate(myTopic)], {
            ...(addedPeerHexes ? { authors: addedPeerHexes } : {}),
            since: floorMs,
            limit: 500,
          }),
        )
        for (let i = page.statements.length - 1; i >= 0; i--) {
          if (closed || dead) return
          const opened = await openGeneralRaw(page.statements[i]!)
          if (opened && remember(opened.message)) {
            recordScopeTime(opened.conversation, opened.message.timeMs)
            push({ kind: 'message', conversation: opened.conversation, message: opened.message })
          }
        }
      } catch {
        // Best-effort 60s catch-up when myTopic was already live; live events still flow.
      }
    }

    const cloneChunks = (chunks: Map<number, Map<string, MessagingScope>>) => {
      const copy = new Map<number, Map<string, MessagingScope>>()
      for (const [id, b] of chunks.entries()) copy.set(id, new Map(b))
      return copy
    }

    const computeSwapCursor = (spec: ChunkSpec, oldWorkers: FeedWorker[]): number => {
      let oldest: number | undefined
      const keySet = new Set(spec.scopeKeys)
      for (const w of oldWorkers) {
        if (w.scopeKeys.some(k => keySet.has(k))) {
          const cand = Math.max(0, w.cursorMs - (w.hasMessage ? RECONNECT_OVERLAP_MS : 60_000))
          if (oldest === undefined || cand < oldest) oldest = cand
        }
      }
      if (oldest !== undefined) return oldest
      for (const k of spec.scopeKeys) {
        const scTime = scopeCursorMs.get(k)
        if (scTime !== undefined) {
          const cand = Math.max(0, scTime - RECONNECT_OVERLAP_MS)
          if (oldest === undefined || cand < oldest) oldest = cand
        }
      }
      return oldest ?? Math.max(0, Date.now() - 60_000)
    }

    const reconcile = async (isSwap: boolean, throwOnPermanentFailure: boolean): Promise<void> => {
      if (closed || dead) return
      const { desiredGeneral, desiredOutgoing } = computeDesiredMaps()
      const totalScopes = desiredGeneral.size + desiredOutgoing.size
      if (totalScopes > MAX_FEED_TOTAL_SCOPES) {
        throw new MessagingError(
          `feed exceeds per-connection scope limit (${totalScopes} > ${MAX_FEED_TOTAL_SCOPES})`,
          'scope_limit',
        )
      }

      const nextGeneralChunks = assignStableChunks(generalChunks, desiredGeneral, nextChunkId)
      const nextOutgoingChunks = assignStableChunks(outgoingChunks, desiredOutgoing, nextChunkId)
      const desired = buildSpecsFromChunks(nextGeneralChunks, nextOutgoingChunks)
      const desiredSigs = new Set(desired.map(s => s.sig))
      const toStop: FeedWorker[] = []
      for (const [sig, worker] of activeWorkers.entries()) {
        if (!desiredSigs.has(sig)) toStop.push(worker)
      }
      const toStart = desired.filter(s => !activeWorkers.has(s.sig))

      if (toStart.length === 0 && toStop.length === 0) {
        generalChunks = nextGeneralChunks
        outgoingChunks = nextOutgoingChunks
        emitCaughtUp()
        return
      }

      const deferLimit = toStop.length > 0
      const started: FeedWorker[] = []
      for (const spec of toStart) {
        const omitInitialSince = !isSwap && explicitSince === undefined
        const startCursor = isSwap
          ? computeSwapCursor(spec, toStop)
          : (explicitSince ?? openedAtMs)
        const w = startWorker(spec, startCursor, omitInitialSince, deferLimit)
        activeWorkers.set(spec.sig, w)
        started.push(w)
      }

      const outcomes = await Promise.all(started.map(w => w.firstReady))
      const failedIdx = outcomes.findIndex(o => o === 'failed')
      if (failedIdx !== -1 && throwOnPermanentFailure) {
        const failErr = started[failedIdx]!.firstError ?? new MessagingError('subscription failed', 'subscribe_failed')
        for (const w of started) activeWorkers.delete(w.sig)
        abortWorkers(started)
        throw failErr
      }

      if (toStop.length > 0) {
        for (const w of toStop) activeWorkers.delete(w.sig)
        abortWorkers(toStop)
      }

      const deferred = started.filter(w => w.firstLimitRefused && w.releaseRetry !== null)
      if (deferred.length > 0) {
        for (const w of deferred) w.releaseRetry!()
        const retryOutcomes = await Promise.all(deferred.map(w => w.firstReady))
        const retryFailIdx = retryOutcomes.findIndex(o => o === 'failed')
        if (retryFailIdx !== -1 && throwOnPermanentFailure) {
          const failErr = deferred[retryFailIdx]!.firstError ?? new MessagingError('subscription failed', 'subscribe_failed')
          for (const w of started) activeWorkers.delete(w.sig)
          abortWorkers(started)
          throw failErr
        }
      }

      generalChunks = nextGeneralChunks
      outgoingChunks = nextOutgoingChunks
      emitCaughtUp()

      if (closed) {
        const leftover = [...activeWorkers.values()]
        activeWorkers.clear()
        abortWorkers(leftover)
      }
    }

    const resolveSpaceBatch = async (refs: MessagingSpaceRef[]): Promise<Map<number | null, string>> => {
      const needsLookup = refs.some(r => r === null || typeof r === 'number')
      const map = new Map<number | null, string>()
      if (!needsLookup) return map
      for (const sp of await this.spaces()) {
        map.set(sp.netuid, sp.id)
      }
      return map
    }

    const resolveOneSpace = (ref: MessagingSpaceRef, netuidMap: Map<number | null, string>): string => {
      if (ref && typeof ref === 'object' && !(ref instanceof Uint8Array) && 'id' in ref) {
        return toHex(ref.id, 32, 'spaceId')
      }
      if (ref === null || typeof ref === 'number') {
        const found = netuidMap.get(ref)
        if (!found) {
          throw new MessagingError(
            `no live messaging space for ${ref === null ? 'general space' : `subnet ${ref}`}`,
            'unknown_space',
          )
        }
        return found
      }
      return toHex(ref, 32, 'spaceId')
    }

    const resolveTargets = async (list: FeedTarget[], dmCache: Map<string, DmPeerEntry>, refreshCachedDms: boolean) => {
      const publicRefs = list.filter((t): t is Extract<FeedTarget, { kind: 'public' }> => t.kind === 'public')
      const netuidMap = await resolveSpaceBatch(publicRefs.map(t => t.space))

      const resolvedPublic: Array<{ key: string; spaceId: string; channelId: number }> = []
      const resolvedGroups: Array<{ topic: string; groupKey: string }> = []
      const dmHexOrder: string[] = []
      const resolveDmHexes: string[] = []
      let enableInbox = false

      for (const t of list) {
        if (t.kind === 'public') {
          const spaceId = resolveOneSpace(t.space, netuidMap)
          const channelId = channelIdU16(t.channelId ?? 0)
          resolvedPublic.push({ key: `public:${spaceId}:${channelId}`, spaceId, channelId })
        } else if (t.kind === 'group') {
          const groupKey = groupKeyHex(t.groupKey)
          const topic = messagingCall<{ topic: string }>('group.topic', { genesis, groupKey }).topic
          resolvedGroups.push({ topic, groupKey })
        } else if (t.kind === 'inbox') {
          if (!kp) throw new MessagingError('inbox target requires options.signer', 'invalid_key')
          enableInbox = true
        } else if (t.kind === 'dm') {
          if (!kp) throw new MessagingError('dm target requires options.signer', 'invalid_key')
          const hex = accountHex(t.peer, this.codec)
          dmHexOrder.push(hex)
          if (refreshCachedDms || !dmCache.has(hex)) resolveDmHexes.push(hex)
        }
      }

      const resolvedDms = new Map(dmCache)
      for (const entry of await Promise.all(
        [...new Set(resolveDmHexes)].map(async peerHex => {
          const peerTarget = await this.resolveEncryptionKey(peerHex)
          const peerTopic = messagingCall<{ topic: string }>('derive.dm_topic', { genesis, recipient: peerTarget }).topic
          return { peerHex, peerSs58: accountSs58(peerHex, this.codec), peerTarget, peerTopic }
        }),
      )) {
        resolvedDms.set(entry.peerHex, entry)
      }

      return { resolvedPublic, resolvedGroups, enableInbox, dmHexOrder, resolvedDms }
    }

    const withRollback = async (mutate: () => void, isSwap: boolean): Promise<void> => {
      const snapPublic = new Map(publicTargets)
      const snapGroups = new Map(groupTargets)
      const snapDms = new Map(dmPeers)
      const snapInbox = inboxEnabled
      const snapGeneralChunks = cloneChunks(generalChunks)
      const snapOutgoingChunks = cloneChunks(outgoingChunks)
      mutate()
      rebuildOutgoingIndex()
      try {
        await reconcile(isSwap, isSwap)
      } catch (err) {
        publicTargets = snapPublic
        groupTargets = snapGroups
        dmPeers = snapDms
        inboxEnabled = snapInbox
        generalChunks = snapGeneralChunks
        outgoingChunks = snapOutgoingChunks
        rebuildOutgoingIndex()
        throw err
      }
    }

    const applyAdd = async (list: FeedTarget[], isSwap: boolean): Promise<void> => {
      const hadMyTopic = myTopic !== null && (inboxEnabled || dmPeers.size > 0)
      const hadInbox = inboxEnabled
      const prevDmKeys = new Set(dmPeers.keys())
      const { resolvedPublic, resolvedGroups, enableInbox, dmHexOrder, resolvedDms } = await resolveTargets(list, dmPeers, isSwap)

      await withRollback(() => {
        for (const p of resolvedPublic) publicTargets.set(p.key, { spaceId: p.spaceId, channelId: p.channelId })
        for (const g of resolvedGroups) groupTargets.set(g.topic, { groupKey: g.groupKey, topic: g.topic })
        if (enableInbox) inboxEnabled = true
        for (const hex of dmHexOrder) dmPeers.set(hex, resolvedDms.get(hex)!)
      }, isSwap)

      // If myTopic was already subscribed, Stream A stayed untouched; replay recent incoming DMs for newly added inbox/peers.
      if (isSwap && hadMyTopic) {
        if (enableInbox && !hadInbox) {
          await replayNewInboxTargets(null)
        } else if (!hadInbox) {
          const newlyAddedPeers = [...new Set(dmHexOrder.filter(h => !prevDmKeys.has(h)))]
          if (newlyAddedPeers.length > 0) await replayNewInboxTargets(newlyAddedPeers)
        }
      }
    }

    const applySetTargets = async (nextTargets: FeedTarget[]): Promise<void> => {
      const { resolvedPublic, resolvedGroups, enableInbox, dmHexOrder, resolvedDms } = await resolveTargets(nextTargets, dmPeers, false)
      await withRollback(() => {
        publicTargets = new Map()
        groupTargets = new Map()
        dmPeers = new Map()
        inboxEnabled = enableInbox
        for (const p of resolvedPublic) publicTargets.set(p.key, { spaceId: p.spaceId, channelId: p.channelId })
        for (const g of resolvedGroups) groupTargets.set(g.topic, { groupKey: g.groupKey, topic: g.topic })
        for (const hex of dmHexOrder) dmPeers.set(hex, resolvedDms.get(hex)!)
      }, true)
      pruneQueueForRemovedTargets()
    }

    const applyRemove = async (list: FeedTarget[]): Promise<void> => {
      const publicRefs = list.filter((t): t is Extract<FeedTarget, { kind: 'public' }> => t.kind === 'public')
      const netuidMap = await resolveSpaceBatch(publicRefs.map(t => t.space))

      const removePublicKeys: string[] = []
      const removeGroupTopics: string[] = []
      const removeDmHexes: string[] = []
      let disableInbox = false

      for (const t of list) {
        if (t.kind === 'public') {
          const spaceId = resolveOneSpace(t.space, netuidMap)
          const channelId = channelIdU16(t.channelId ?? 0)
          removePublicKeys.push(`public:${spaceId}:${channelId}`)
        } else if (t.kind === 'group') {
          const groupKey = groupKeyHex(t.groupKey)
          const topic = messagingCall<{ topic: string }>('group.topic', { genesis, groupKey }).topic
          removeGroupTopics.push(topic)
        } else if (t.kind === 'inbox') {
          disableInbox = true
        } else if (t.kind === 'dm') {
          removeDmHexes.push(accountHex(t.peer, this.codec))
        }
      }

      await withRollback(() => {
        for (const k of removePublicKeys) publicTargets.delete(k)
        for (const t of removeGroupTopics) groupTargets.delete(t)
        if (disableInbox) inboxEnabled = false
        for (const h of removeDmHexes) dmPeers.delete(h)
      }, true)
      pruneQueueForRemovedTargets()
    }

    const runMutation = (fn: () => Promise<void>): Promise<void> => {
      if (closed || dead) return Promise.reject(new MessagingError('feed is closed', 'closed'))
      const next = mutationChain.then(async () => {
        if (closed || dead) throw new MessagingError('feed is closed', 'closed')
        await fn()
      })
      mutationChain = next.catch(() => {})
      return next
    }

    const close = async (): Promise<void> => {
      if (closed) return
      closed = true
      options.signal?.removeEventListener('abort', onExternalAbort)
      queue.length = 0
      while (waiters.length > 0) {
        waiters.shift()!({ value: undefined, done: true })
      }
      const workers = [...activeWorkers.values()]
      activeWorkers.clear()
      abortWorkers(workers)
      await Promise.resolve()
    }

    const onExternalAbort = () => {
      void close()
    }
    if (options.signal?.aborted) {
      closed = true
    } else {
      options.signal?.addEventListener('abort', onExternalAbort, { once: true })
    }

    if (!closed && targets.length > 0) {
      try {
        await runMutation(() => applyAdd(targets, false))
      } catch (err) {
        await close()
        throw err
      }
    }

    const feed: MessagingFeed = {
      add(input) {
        if (closed || dead) return Promise.reject(new MessagingError('feed is closed', 'closed'))
        const list = Array.isArray(input) ? input : [input]
        if (list.length === 0) return Promise.resolve()
        return runMutation(() => applyAdd(list, true))
      },
      remove(input) {
        if (closed || dead) return Promise.reject(new MessagingError('feed is closed', 'closed'))
        const list = Array.isArray(input) ? input : [input]
        if (list.length === 0) return Promise.resolve()
        return runMutation(() => applyRemove(list))
      },
      setTargets(nextTargets) {
        if (closed || dead) return Promise.reject(new MessagingError('feed is closed', 'closed'))
        return runMutation(() => applySetTargets(nextTargets))
      },
      close,
      [Symbol.asyncIterator]() {
        return {
          next(): Promise<IteratorResult<FeedEvent>> {
            if (queue.length > 0) return Promise.resolve({ value: queue.shift()!, done: false })
            if (closed || dead) return Promise.resolve({ value: undefined, done: true })
            return new Promise<IteratorResult<FeedEvent>>(resolve => {
              waiters.push(resolve)
            })
          },
          async return(): Promise<IteratorResult<FeedEvent>> {
            await close()
            return { value: undefined, done: true }
          },
        }
      },
    }

    return feed
  }

  // --- Replaceable slot records, self-sync, profiles & chat-UI helpers ------

  slotId(nameOrHex: MessagingBytesLike): string {
    if (nameOrHex instanceof Uint8Array) return toHex(nameOrHex, 32, 'slot')
    const s = nameOrHex.trim()
    if (/^0x[0-9a-fA-F]{64}$/.test(s)) return toHex(s, 32, 'slot')
    return messagingCall<{ hash: string }>('derive.topic', { kind: 'slot', name: s }).hash
  }

  private async derivedTopic(kind: 'profile' | 'selfRecord' | 'spaceMeta', params: Record<string, string>): Promise<string> {
    return messagingCall<{ hash: string }>('derive.topic', {
      kind,
      genesis: await this.genesisHash(),
      ...params,
    }).hash
  }

  async putRecord(
    signer: MessagingSigner,
    topic: MessagingBytesLike,
    slot: MessagingBytesLike,
    data: string | Uint8Array,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    const built = await this.signRawStatement(signer, scopePrivate(topic), data, {
      ...options,
      channel: this.slotId(slot),
    })
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  private toRecord(verified: any, fallbackSlot = ''): VerifiedRecord {
    const authorHex = String(verified.author)
    const bytes = hexBytes(String(verified.data))
    const text = decodeUtf8(bytes)
    let parsedJson: unknown = null
    if (text !== null) {
      try {
        parsedJson = JSON.parse(text)
      } catch {
        parsedJson = null
      }
    }
    return {
      id: String(verified.hash),
      author: accountSs58(authorHex, this.codec),
      authorHex,
      signer: String(verified.signer),
      slot: String(verified.channel ?? fallbackSlot),
      timeMs: Number(verified.time),
      data: bytes,
      text,
      json: parsedJson,
    }
  }

  async readRecords(
    topic: MessagingBytesLike,
    options: { authors?: MessagingBytesLike | MessagingBytesLike[]; slot?: MessagingBytesLike; limit?: number } = {},
  ): Promise<VerifiedRecord[]> {
    const genesis = await this.genesisHash()
    const wantTopic = toHex(topic, 32, 'topic')
    const wantSlot = options.slot !== undefined ? this.slotId(options.slot) : null
    const allowedAuthors = options.authors !== undefined ? new Set(normalizeAuthors(options.authors, this.codec)) : null
    const cache = new Map<string, boolean>()
    const latest = new Map<string, VerifiedRecord>()
    const reqLimit = options.limit ?? 100
    const maxScan = wantSlot !== null ? Math.max(reqLimit, 512) : reqLimit
    let cursor: [number, string] | undefined
    let scanned = 0
    while (scanned < maxScan) {
      const page = await this.readStatements(
        this.filterScopes([scopePrivate(wantTopic)], {
          authors: options.authors,
          cursor,
          limit: Math.min(reqLimit, maxScan - scanned),
        }),
      )
      scanned += page.statements.length
      for (const raw of page.statements) {
        let ver: any
        try {
          ver = messagingCall('statement.verify', { genesis, raw })
        } catch (err) {
          if (err instanceof MessagingError) continue
          throw err
        }
        const scope = ver.scope as { kind?: string; topic?: string } | undefined
        if (!scope || scope.kind !== 'private' || String(scope.topic) !== wantTopic) continue
        if (ver.channel == null) continue
        const ch = String(ver.channel)
        if (wantSlot !== null && ch !== wantSlot) continue
        const authorHex = String(ver.author)
        const signerHex = String(ver.signer)
        if (allowedAuthors !== null && !allowedAuthors.has(authorHex)) continue
        if (!(await this.checkSigner(authorHex, signerHex, cache))) continue
        const rec = this.toRecord(ver, ch)
        const k = `${authorHex}:${ch}`
        const prev = latest.get(k)
        if (!prev || rec.timeMs > prev.timeMs || (rec.timeMs === prev.timeMs && rec.id > prev.id)) {
          latest.set(k, rec)
        }
      }
      if (
        wantSlot === null
        || latest.size > 0
        || !page.truncated
        || !page.nextCursor
        || (cursor && page.nextCursor[0] === cursor[0] && page.nextCursor[1] === cursor[1])
      ) {
        break
      }
      cursor = page.nextCursor
    }
    return [...latest.values()].sort((a, b) => (b.timeMs !== a.timeMs ? b.timeMs - a.timeMs : b.id.localeCompare(a.id)))
  }

  async putSelfRecord(
    signer: MessagingSigner,
    slot: MessagingBytesLike,
    data: string | Uint8Array,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      slot: this.slotId(slot),
      timeMs: this.nextTimeMs(options.timeMs),
      data: payloadHex(data),
    }
    if (options.author != null) payload.author = accountHex(options.author, this.codec)
    const built = messagingCall<{ hash: string; raw: string }>(
      'record.build_self',
      payload,
      signer,
      options.useHotkey ?? false,
    )
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  async readSelfRecord(
    signer: MessagingSigner,
    slot: MessagingBytesLike,
    options: { author?: MessagingBytesLike | null; useHotkey?: boolean } = {},
  ): Promise<VerifiedRecord | null> {
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const genesis = await this.genesisHash()
    const wantSlot = this.slotId(slot)
    const mePub = accountHex(kp.ss58Address, this.codec)
    const topic = await this.derivedTopic('selfRecord', { account: mePub })
    const authHex = accountHex(options.author ?? kp.ss58Address, this.codec)
    const page = await this.readStatements(this.filterScopes([scopePrivate(topic)], { authors: [authHex], limit: 50 }))
    const cache = new Map<string, boolean>()
    let best: VerifiedRecord | null = null
    for (const raw of page.statements) {
      let opened: any
      try {
        opened = messagingCall('record.open_self', { genesis, raw, slot: wantSlot }, kp)
      } catch (err) {
        if (err instanceof MessagingError) continue
        throw err
      }
      const authorHex = String(opened.author)
      const signerHex = String(opened.signer)
      if (authorHex !== authHex || signerHex !== mePub) continue
      if (!(await this.checkSigner(authorHex, signerHex, cache))) continue
      const rec = this.toRecord(opened, wantSlot)
      if (!best || rec.timeMs > best.timeMs || (rec.timeMs === best.timeMs && rec.id > best.id)) {
        best = rec
      }
    }
    return best
  }

  async saveGroups(
    signer: MessagingSigner,
    groups: Record<string, MessagingGroupRef>,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    const normalized: Record<string, string> = {}
    for (const [name, key] of Object.entries(groups)) {
      normalized[name] = groupKeyHex(key)
    }
    return this.putSelfRecord(signer, 'groups', JSON.stringify({ v: 1, groups: normalized }), options)
  }

  async loadGroups(
    signer: MessagingSigner,
    options: { author?: MessagingBytesLike | null; useHotkey?: boolean } = {},
  ): Promise<Record<string, string>> {
    const rec = await this.readSelfRecord(signer, 'groups', options)
    if (!rec) return {}
    const obj = rec.json as { groups?: Record<string, unknown> } | null
    if (!obj || typeof obj !== 'object' || !obj.groups || typeof obj.groups !== 'object') {
      throw new MessagingError('corrupted groups self-sync record', 'invalid_payload')
    }
    const out: Record<string, string> = {}
    for (const [name, key] of Object.entries(obj.groups)) {
      if (typeof key === 'string') {
        try {
          out[name] = toHex(key, 32, 'groupKey')
        } catch {
          // ignore malformed entry
        }
      }
    }
    return out
  }

  async setProfile(
    signer: MessagingSigner,
    profile: Record<string, unknown>,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const accHex = accountHex(options.author ?? kp.ss58Address, this.codec)
    const topic = await this.derivedTopic('profile', { account: accHex })
    return this.putRecord(signer, topic, 'profile', JSON.stringify(profile), options)
  }

  async getProfile(account: MessagingBytesLike): Promise<Record<string, unknown> | null> {
    const accHex = accountHex(account, this.codec)
    const topic = await this.derivedTopic('profile', { account: accHex })
    const recs = await this.readRecords(topic, { authors: [accHex], slot: 'profile', limit: 4 })
    const j = recs[0]?.json
    return j && typeof j === 'object' && !Array.isArray(j) ? (j as Record<string, unknown>) : null
  }

  async pinMessage(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    messageId: MessagingBytesLike,
    options: {
      channelId?: number
      note?: string
      author?: MessagingBytesLike | null
      timeMs?: number
      useHotkey?: boolean
      check?: boolean
    } = {},
  ): Promise<SentStatement> {
    const spaceHex = await this.resolveSpaceId(space)
    const topic = await this.derivedTopic('spaceMeta', { space: spaceHex })
    const ch = channelIdU16(options.channelId ?? 0)
    const body: Record<string, unknown> = {
      messageId: toHex(messageId, 32, 'messageId'),
      channelId: ch,
    }
    if (options.note !== undefined) body.note = options.note
    return this.putRecord(signer, topic, `pin:${ch}`, JSON.stringify(body), options)
  }

  async getPin(space: MessagingSpaceRef, options: { channelId?: number } = {}): Promise<Record<string, unknown> | null> {
    const spaceHex = await this.resolveSpaceId(space)
    const allowed: string[] = []
    for (const sp of await this.spaces()) {
      if (sp.id === spaceHex) {
        if (sp.owner) allowed.push(sp.owner)
        allowed.push(...sp.moderators)
        break
      }
    }
    if (allowed.length === 0) return null
    const topic = await this.derivedTopic('spaceMeta', { space: spaceHex })
    const ch = Math.trunc(options.channelId ?? 0)
    const recs = await this.readRecords(topic, {
      authors: [...new Set(allowed)],
      slot: `pin:${ch}`,
      limit: 16,
    })
    const j = recs[0]?.json
    if (!j || typeof j !== 'object' || Array.isArray(j)) return null
    return { ...(j as Record<string, unknown>), pinnedBy: recs[0]!.author, timeMs: recs[0]!.timeMs }
  }

  async listConversations(
    signer: MessagingSigner,
    options: { limit?: number; useHotkey?: boolean } = {},
  ): Promise<ConversationSummary[]> {
    const page = await this.readInbox(signer, { limit: options.limit ?? 200, useHotkey: options.useHotkey })
    const grouped = new Map<string, VerifiedMessage[]>()
    for (const msg of page.messages) {
      const list = grouped.get(msg.authorHex)
      if (list) list.push(msg)
      else grouped.set(msg.authorHex, [msg])
    }
    const out: ConversationSummary[] = []
    for (const [peerHex, msgs] of grouped.entries()) {
      let last = msgs[0]!
      for (const m of msgs) {
        if (m.timeMs > last.timeMs || (m.timeMs === last.timeMs && m.id > last.id)) last = m
      }
      out.push({ peer: last.author, peerHex, lastMessage: last, messageCount: msgs.length })
    }
    return out.sort((a, b) =>
      b.lastMessage.timeMs !== a.lastMessage.timeMs
        ? b.lastMessage.timeMs - a.lastMessage.timeMs
        : b.lastMessage.id.localeCompare(a.lastMessage.id),
    )
  }

  async resolveAuthors(accounts: MessagingBytesLike[]): Promise<Record<string, AuthorProfile>> {
    const uniqueHex = [...new Set(accounts.map(a => accountHex(a, this.codec)))]
    if (uniqueHex.length === 0) return {}
    const spacesList = await this.spaces()
    const owned = new Map<string, number[]>()
    const moderated = new Map<string, (number | null)[]>()
    for (const sp of spacesList) {
      if (sp.owner && sp.netuid != null) {
        const k = accountHex(sp.owner, this.codec)
        owned.set(k, [...(owned.get(k) ?? []), sp.netuid])
      }
      for (const mod of sp.moderators) {
        const k = accountHex(mod, this.codec)
        moderated.set(k, [...(moderated.get(k) ?? []), sp.netuid])
      }
    }
    const profiles = await Promise.all(uniqueHex.map(a => this.getProfile(a)))
    const out: Record<string, AuthorProfile> = {}
    for (let i = 0; i < uniqueHex.length; i++) {
      const accHex = uniqueHex[i]!
      const ss58 = accountSs58(accHex, this.codec)
      const prof = profiles[i] ?? null
      const rawName = prof?.name ?? prof?.display_name
      let displayName = typeof rawName === 'string' && rawName ? rawName : null
      const bio = typeof prof?.bio === 'string' && prof.bio ? prof.bio : null
      if (!displayName) {
        try {
          const ident = (await this.client.query('SubtensorModule', 'IdentitiesV2', [ss58])) as any
          if (ident && typeof ident === 'object' && ident.name) {
            displayName =
              typeof ident.name === 'string'
                ? ident.name
                : decodeUtf8(Uint8Array.from(ident.name)) || null
          }
        } catch {
          // ignore identity lookup failure
        }
      }
      out[ss58] = {
        account: ss58,
        accountHex: accHex,
        displayName,
        bio,
        ownedSubnets: [...new Set(owned.get(accHex) ?? [])].sort((a, b) => a - b),
        moderatedSubnets: moderated.get(accHex) ?? [],
        profile: prof,
      }
    }
    return out
  }
}

export function createMessagingClient(
  client: MessagingHostClient,
  codec: MessagingCodecAdapter,
): MessagingClient {
  return new MessagingClient(client, codec)
}
